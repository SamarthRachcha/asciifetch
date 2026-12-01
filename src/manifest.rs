//! On-disk record for one cached render.

use serde::{Deserialize, Serialize};

/// Bump [`crate::cache::SCHEMA`] alongside any change to this struct; entries
/// written under an older schema are treated as a miss.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Manifest {
    pub schema: u32,
    pub frame_count: u32,
    pub fps: f32,
    pub cols: u16,
    pub rows: u16,
    pub source: String,
    pub converter: String,
    pub ffmpeg: String,
    pub last_used_unix: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_roundtrip() {
        let manifest = Manifest {
            schema: crate::cache::SCHEMA,
            frame_count: 24,
            fps: 12.5,
            cols: 80,
            rows: 24,
            source: "example.mp4".to_string(),
            converter: "chafa".to_string(),
            ffmpeg: "ffmpeg 7".to_string(),
            last_used_unix: 1_700_000_000,
        };

        let json = serde_json::to_string(&manifest).unwrap();
        let back: Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(manifest, back);
    }
}
