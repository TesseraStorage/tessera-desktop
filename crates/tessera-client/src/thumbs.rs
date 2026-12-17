//! JPEG thumbnails, 320 px on the long side. Images are decoded in-process.
//! Videos use the ffmpeg sidecar and only need a local file or a stream URL.

use std::io::Cursor;
use std::path::Path;

use image::imageops::FilterType;

const EDGE: u32 = 320;

pub fn jpeg_from_image(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let image = image::load_from_memory(bytes).map_err(|err| err.to_string())?;
    encode(image)
}

pub fn jpeg_from_video(ffmpeg: &Path, input: &Path) -> Result<Vec<u8>, String> {
    // Frame 0 is often black. Seek past the leader, then let the thumbnail
    // filter keep the highest-contrast frame in that run.
    let mut last = "could not read a video frame".to_string();
    for ss in ["10", "3", "1"] {
        match grab_frame(ffmpeg, input, ss) {
            Ok(bytes) => return Ok(bytes),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn grab_frame(ffmpeg: &Path, input: &Path, ss: &str) -> Result<Vec<u8>, String> {
    let dir = tempfile_dir()?;
    let output = dir.join("thumb.jpg");
    let status = tessera_model::process::command(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-ss", ss, "-i"])
        .arg(input)
        .args(["-frames:v", "1", "-vf", "thumbnail,scale=320:-2"])
        .arg(&output)
        .status()
        .map_err(|err| err.to_string())?;
    if !status.success() || !output.exists() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("could not read a video frame".into());
    }
    let bytes = std::fs::read(&output).map_err(|err| err.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    jpeg_from_image(&bytes).or(Ok(bytes))
}

fn encode(image: image::DynamicImage) -> Result<Vec<u8>, String> {
    let scaled = if image.width() <= EDGE && image.height() <= EDGE {
        image
    } else {
        image.resize(
            EDGE,
            image.height() * EDGE / image.width().max(1),
            FilterType::Triangle,
        )
    };
    let mut bytes = Vec::new();
    scaled
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
        .map_err(|err| err.to_string())?;
    Ok(bytes)
}

fn tempfile_dir() -> Result<std::path::PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("tessera-thumb-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_a_png_to_jpeg() {
        let mut image = image::RgbImage::new(800, 400);
        image.put_pixel(0, 0, image::Rgb([20, 40, 60]));
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let jpeg = jpeg_from_image(&png).unwrap();
        assert!(jpeg.len() > 100);
        let back = image::load_from_memory(&jpeg).unwrap();
        assert!(back.width() <= EDGE);
        assert!(back.height() <= EDGE);
    }
}
