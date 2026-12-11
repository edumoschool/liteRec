//! Native WASAPI audio capture (system loopback + microphone) straight to WAV.
//!
//! FFmpeg on Windows cannot capture system audio (loopback) without third-party
//! virtual devices, so we capture it here with ~zero overhead: a 10 ms polling
//! thread that copies the shared-mode mix buffer into a buffered WAV writer.
//! Loopback delivers no packets while nothing is playing, so we pad silence
//! against the wall clock to keep audio perfectly aligned with video.

use serde::Serialize;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Serialize, Clone, Debug)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub default: bool,
}

#[derive(Clone, Debug)]
pub enum AudioSource {
    Loopback,
    Mic(Option<String>),
}

pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<(), String>>>,
    pub started: Instant,
    pub path: PathBuf,
}

impl AudioCapture {
    pub fn start(source: AudioSource, path: PathBuf) -> Result<AudioCapture, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Result<Instant, String>>();
        let stop2 = stop.clone();
        let p2 = path.clone();
        let handle = std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || imp::run(source, &p2, stop2, tx))
            .map_err(|e| e.to_string())?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(started)) => Ok(AudioCapture {
                stop,
                handle: Some(handle),
                started,
                path,
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err("Audio device did not start".into())
            }
        }
    }

    pub fn stop(mut self) -> Result<PathBuf, String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            h.join().map_err(|_| "audio thread panicked".to_string())??;
        }
        Ok(self.path.clone())
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Minimal streaming WAV writer that copies the device's WAVEFORMATEX verbatim
/// (works for float/PCM/extensible formats alike).
struct WavWriter {
    w: BufWriter<File>,
    data_bytes: u64,
    data_size_pos: u64,
}

impl WavWriter {
    fn create(path: &Path, fmt: &[u8]) -> std::io::Result<Self> {
        let mut w = BufWriter::with_capacity(1 << 16, File::create(path)?);
        w.write_all(b"RIFF")?;
        w.write_all(&0u32.to_le_bytes())?;
        w.write_all(b"WAVE")?;
        w.write_all(b"fmt ")?;
        w.write_all(&(fmt.len() as u32).to_le_bytes())?;
        w.write_all(fmt)?;
        if fmt.len() % 2 == 1 {
            w.write_all(&[0])?;
        }
        w.write_all(b"data")?;
        let data_size_pos = 4 + 4 + 4 + 4 + 4 + fmt.len() as u64 + (fmt.len() as u64 % 2) + 4;
        w.write_all(&0u32.to_le_bytes())?;
        Ok(Self {
            w,
            data_bytes: 0,
            data_size_pos,
        })
    }
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.data_bytes += data.len() as u64;
        self.w.write_all(data)
    }
    fn zeros(&mut self, mut n: usize) -> std::io::Result<()> {
        const Z: [u8; 4096] = [0u8; 4096];
        while n > 0 {
            let k = n.min(Z.len());
            self.write(&Z[..k])?;
            n -= k;
        }
        Ok(())
    }
    fn finish(mut self) -> std::io::Result<()> {
        self.w.flush()?;
        let mut f = self.w.into_inner().map_err(|e| e.into_error())?;
        let data = self.data_bytes.min(u32::MAX as u64 - 64) as u32;
        f.seek(SeekFrom::Start(self.data_size_pos))?;
        f.write_all(&data.to_le_bytes())?;
        f.seek(SeekFrom::Start(4))?;
        let riff = (self.data_size_pos as u32 + 4 - 8).saturating_add(data);
        f.write_all(&riff.to_le_bytes())?;
        f.flush()
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows::core::{Interface, HSTRING, PWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;

    struct ComGuard;
    impl ComGuard {
        fn new() -> Self {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            ComGuard
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    fn e(err: windows::core::Error) -> String {
        format!("{} (0x{:08X})", err.message(), err.code().0)
    }

    unsafe fn pwstr_to_string(p: PWSTR) -> String {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
        s
    }

    pub fn list_mics() -> Vec<AudioDevice> {
        let _com = ComGuard::new();
        let mut out = Vec::new();
        unsafe {
            let Ok(en) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return out;
            };
            let default_id = en
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .ok()
                .and_then(|d| d.GetId().ok())
                .map(|p| pwstr_to_string(p))
                .unwrap_or_default();
            let Ok(col) = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
                return out;
            };
            let n = col.GetCount().unwrap_or(0);
            for i in 0..n {
                let Ok(dev) = col.Item(i) else { continue };
                let Ok(idp) = dev.GetId() else { continue };
                let id = pwstr_to_string(idp);
                let name = dev
                    .OpenPropertyStore(STGM_READ)
                    .and_then(|st| st.GetValue(&PKEY_Device_FriendlyName))
                    .map(|v| v.to_string())
                    .unwrap_or_else(|_| format!("Microphone {}", i + 1));
                out.push(AudioDevice {
                    default: id == default_id,
                    id,
                    name,
                });
            }
        }
        out.sort_by_key(|d| !d.default);
        out
    }

    pub fn run(
        source: AudioSource,
        path: &Path,
        stop: Arc<AtomicBool>,
        ready: mpsc::Sender<Result<Instant, String>>,
    ) -> Result<(), String> {
        let _com = ComGuard::new();
        let setup = unsafe { setup(&source, path) };
        let (client, capture, mut wav, block_align, rate) = match setup {
            Ok(v) => v,
            Err(err) => {
                let _ = ready.send(Err(err.clone()));
                return Err(err);
            }
        };
        let loopback = matches!(source, AudioSource::Loopback);
        if let Err(err) = unsafe { client.Start() } {
            let msg = e(err);
            let _ = ready.send(Err(msg.clone()));
            return Err(msg);
        }
        let started = Instant::now();
        let _ = ready.send(Ok(started));

        let mut frames_written: u64 = 0;
        // Pad silence when the device falls this far behind the wall clock.
        let slack = if loopback { rate as u64 / 10 } else { rate as u64 / 4 };
        let mut result: Result<(), String> = Ok(());
        'outer: while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            loop {
                let n = match unsafe { capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(err) => {
                        // Device unplugged / format changed: keep the file valid.
                        result = Err(e(err));
                        break 'outer;
                    }
                };
                if n == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(err) =
                    unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
                {
                    result = Err(e(err));
                    break 'outer;
                }
                let bytes = frames as usize * block_align;
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                let w = if silent || data.is_null() {
                    wav.zeros(bytes)
                } else {
                    wav.write(unsafe { std::slice::from_raw_parts(data, bytes) })
                };
                unsafe {
                    let _ = capture.ReleaseBuffer(frames);
                }
                if let Err(err) = w {
                    result = Err(err.to_string());
                    break 'outer;
                }
                frames_written += frames as u64;
            }
            let expected = (started.elapsed().as_secs_f64() * rate as f64) as u64;
            if expected > frames_written + slack {
                let pad = expected - frames_written - slack / 4;
                if wav.zeros(pad as usize * block_align).is_err() {
                    break;
                }
                frames_written += pad;
            }
        }
        unsafe {
            let _ = client.Stop();
        }
        wav.finish().map_err(|e| e.to_string())?;
        // A mid-recording device error still leaves a usable (shorter) file.
        if let Err(err) = result {
            eprintln!("audio capture ended early: {err}");
        }
        Ok(())
    }

    unsafe fn setup(
        source: &AudioSource,
        path: &Path,
    ) -> Result<(IAudioClient, IAudioCaptureClient, WavWriter, usize, u32), String> {
        let en: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e)?;
        let device = match source {
            AudioSource::Loopback => en.GetDefaultAudioEndpoint(eRender, eConsole),
            AudioSource::Mic(None) => en.GetDefaultAudioEndpoint(eCapture, eConsole),
            AudioSource::Mic(Some(id)) => en
                .GetDevice(&HSTRING::from(id.as_str()))
                .or_else(|_| en.GetDefaultAudioEndpoint(eCapture, eConsole)),
        }
        .map_err(|err| format!("No audio device: {}", e(err)))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(e)?;
        let pwfx = client.GetMixFormat().map_err(e)?;
        let fmt = &*pwfx;
        let block_align = fmt.nBlockAlign as usize;
        let rate = fmt.nSamplesPerSec;
        let fmt_len = 18 + fmt.cbSize as usize;
        let fmt_bytes = std::slice::from_raw_parts(pwfx as *const u8, fmt_len).to_vec();
        let flags = if matches!(source, AudioSource::Loopback) {
            AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            0
        };
        // 200 ms shared buffer; we drain it every 10 ms.
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, pwfx, None);
        CoTaskMemFree(Some(pwfx as *const core::ffi::c_void));
        init.map_err(e)?;
        let capture: IAudioCaptureClient = client.GetService().map_err(e)?;
        let _ = capture.as_raw();
        let wav = WavWriter::create(path, &fmt_bytes).map_err(|e| e.to_string())?;
        Ok((client, capture, wav, block_align, rate))
    }
}

#[cfg(windows)]
pub use imp::list_mics;
