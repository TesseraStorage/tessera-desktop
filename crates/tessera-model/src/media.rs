//! Which files play natively, and which need the ffmpeg sidecar.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    VideoNative,
    VideoRemux,
    Other,
}

impl MediaKind {
    pub fn is_video(self) -> bool {
        matches!(self, Self::VideoNative | Self::VideoRemux)
    }

    pub fn is_image(self) -> bool {
        matches!(self, Self::Image)
    }

    pub fn needs_ffmpeg(self) -> bool {
        matches!(self, Self::VideoRemux)
    }
}

/// MP4 and MOV may store the moov atom at the end of the file. WebM does not.
pub fn prefetch_tail(path: &str) -> bool {
    matches!(extension(path).as_str(), "mp4" | "m4v" | "mov")
}

pub fn media_kind(path: &str) -> MediaKind {
    let ext = extension(path);
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "tif" | "tiff" => MediaKind::Image,
        "mp4" | "m4v" | "mov" | "webm" => MediaKind::VideoNative,
        "mkv" | "avi" | "wmv" | "flv" | "mpeg" | "mpg" | "ts" | "m2ts" | "ogv" | "3gp" => {
            MediaKind::VideoRemux
        }
        _ => MediaKind::Other,
    }
}

pub fn content_type(kind: MediaKind, path: &str) -> &'static str {
    match kind {
        MediaKind::VideoNative => match extension(path).as_str() {
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            _ => "video/mp4",
        },
        MediaKind::VideoRemux => "video/mp4",
        MediaKind::Image => match extension(path).as_str() {
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => "image/jpeg",
        },
        MediaKind::Other => "application/octet-stream",
    }
}

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() && ext.len() < 8 => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_video_does_not_use_ffmpeg() {
        assert_eq!(media_kind("a/Movie.MP4"), MediaKind::VideoNative);
        assert_eq!(media_kind("a/clip.webm"), MediaKind::VideoNative);
        assert_eq!(media_kind("a/clip.mov"), MediaKind::VideoNative);
        assert!(!media_kind("a/clip.mp4").needs_ffmpeg());
        assert!(media_kind("a/clip.mkv").needs_ffmpeg());
        assert!(media_kind("a/clip.avi").needs_ffmpeg());
        assert!(media_kind("a/pic.JPG").is_image());
    }
}
