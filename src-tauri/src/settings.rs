use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct SourceSpec {
    /// "display" | "region" | "window"
    pub kind: String,
    /// DisplayInfo.id
    pub display: String,
    /// Region relative to the display's top-left, physical pixels.
    pub region: Option<crate::platform::Rect>,
    pub window: Option<i64>,
    pub window_title: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub output_dir: String,
    pub fps: u32,
    /// 0 = small, 1 = balanced, 2 = high
    pub quality: u8,
    /// 0 = keep native resolution, else cap output height (keeps aspect).
    pub max_height: u32,
    /// "auto" or an encoder id.
    pub encoder: String,
    pub cursor: bool,
    pub countdown: u32,
    pub hide_on_record: bool,
    pub system_audio: bool,
    pub mic: bool,
    pub mic_device: Option<String>,
    pub low_end: bool,
    pub source: SourceSpec,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            output_dir: String::new(),
            fps: 30,
            quality: 1,
            max_height: 1080,
            encoder: "auto".into(),
            cursor: true,
            countdown: 3,
            hide_on_record: true,
            system_audio: true,
            mic: false,
            mic_device: None,
            low_end: false,
            source: SourceSpec {
                kind: "display".into(),
                ..Default::default()
            },
        }
    }
}

impl Settings {
    pub fn load(dir: &Path, default_output: PathBuf) -> Settings {
        let mut s: Settings = std::fs::read_to_string(dir.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        if s.output_dir.trim().is_empty() {
            s.output_dir = default_output.to_string_lossy().into_owned();
        }
        s.sanitize();
        s
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let tmp = dir.join("settings.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, dir.join("settings.json")).map_err(|e| e.to_string())
    }

    pub fn sanitize(&mut self) {
        self.fps = self.fps.clamp(5, 60);
        self.quality = self.quality.min(2);
        self.countdown = self.countdown.min(10);
        if self.source.kind.is_empty() {
            self.source.kind = "display".into();
        }
    }

    /// Effective capture parameters after applying low-end mode caps.
    pub fn effective_fps(&self) -> u32 {
        if self.low_end {
            self.fps.min(24)
        } else {
            self.fps
        }
    }
    pub fn effective_max_height(&self) -> u32 {
        if self.low_end {
            if self.max_height == 0 { 720 } else { self.max_height.min(720) }
        } else {
            self.max_height
        }
    }
}
