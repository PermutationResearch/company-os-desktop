//! Validated local imports for chat wallpaper. Call from a background executor.

use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use image::{ImageReader, Limits};
use sha2::{Digest, Sha256};

use super::preferences::CustomImage;

pub const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_DIMENSION: u32 = 8192;
pub const MAX_PIXELS: u64 = 32_000_000;

const MANAGED_DIRECTORY: &str = "backgrounds";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }
}

#[derive(Debug)]
pub struct LoadedImage {
    pub bytes: Vec<u8>,
    pub format: ImageFormat,
}

/// Validate the actual image, then save an atomic, content-addressed copy.
/// Moving or deleting the source cannot break an already-imported background.
pub fn import_image(source: &Path, data_dir: &Path) -> Result<CustomImage, String> {
    let bytes = read_bounded(source)?;
    let format = validate_image(&bytes)?;
    let file_name = content_file_name(&bytes, format);
    let custom = CustomImage {
        file_name,
        label: image_label(source),
    };

    let directory = managed_directory(data_dir, true)?;
    let destination = directory.join(&custom.file_name);
    // The same upload can be reused without another write. An incomplete copy
    // from an older build may be repaired below, but never used as-is.
    if load_custom(&custom, data_dir).is_ok() {
        return Ok(custom);
    }

    let temporary = directory.join(format!(".import-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|_| {
        "The image could not be saved. Check the app's storage permissions.".to_owned()
    })?;
    let _cleanup = TemporaryImport(temporary.clone());
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "The image could not be saved. Check available disk space.".to_owned())?;
    drop(file);
    fs::rename(&temporary, &destination).map_err(|_| {
        "The image could not be saved. Check the app's storage permissions.".to_owned()
    })?;
    Ok(custom)
}

/// Load only a validated managed file. Metadata cannot supply an arbitrary path.
pub fn load_custom(custom: &CustomImage, data_dir: &Path) -> Result<LoadedImage, String> {
    if !valid_file_name(&custom.file_name) {
        return Err("The saved background is invalid. Choose the picture again.".to_owned());
    }
    let directory = managed_directory(data_dir, false)?;
    let path = directory.join(&custom.file_name);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|_| "The uploaded background is missing. Choose the picture again.".to_owned())?;
    if !metadata.file_type().is_file() {
        return Err("The saved background is invalid. Choose the picture again.".to_owned());
    }
    let bytes = read_bounded(&path)?;
    let format = validate_image(&bytes)?;
    if custom.file_name != content_file_name(&bytes, format) {
        return Err("The saved background has changed. Choose the picture again.".to_owned());
    }
    Ok(LoadedImage { bytes, format })
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path)
        .map_err(|_| "The image could not be opened. Choose an available local file.".to_owned())?;
    let metadata = file
        .metadata()
        .map_err(|_| "The image could not be read. Choose another file.".to_owned())?;
    if !metadata.is_file() {
        return Err("Choose an image file, rather than a folder.".to_owned());
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err("Choose an image smaller than 20 MB.".to_owned());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "The image could not be read. Choose another file.".to_owned())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("Choose an image smaller than 20 MB.".to_owned());
    }
    Ok(bytes)
}

fn validate_image(bytes: &[u8]) -> Result<ImageFormat, String> {
    let decoder_format = image::guess_format(bytes)
        .map_err(|_| "Choose a valid PNG, JPEG, WebP, or GIF image.".to_owned())?;
    let format = match decoder_format {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Gif => ImageFormat::Gif,
        _ => return Err("Choose a PNG, JPEG, WebP, or GIF image.".to_owned()),
    };
    let limits = || {
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_DIMENSION);
        limits.max_image_height = Some(MAX_DIMENSION);
        limits.max_alloc = Some(256 * 1024 * 1024);
        limits
    };
    let mut header = ImageReader::with_format(Cursor::new(bytes), decoder_format);
    header.limits(limits());
    let (width, height) = header.into_dimensions().map_err(image_error)?;
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err("Choose an image up to 8192 pixels per side and 32 megapixels.".to_owned());
    }
    // A header/extension check alone admits corrupt and truncated payloads.
    // Decode with bounded allocations before any managed file is changed.
    let mut reader = ImageReader::with_format(Cursor::new(bytes), decoder_format);
    reader.limits(limits());
    reader.decode().map_err(image_error)?;
    Ok(format)
}

fn image_error(error: image::ImageError) -> String {
    match error {
        image::ImageError::Limits(_) => {
            "Choose an image up to 8192 pixels per side and 32 megapixels.".to_owned()
        }
        _ => "This image could not be decoded. Choose a valid PNG, JPEG, WebP, or GIF file."
            .to_owned(),
    }
}

fn managed_directory(data_dir: &Path, create: bool) -> Result<PathBuf, String> {
    let directory = data_dir.join(MANAGED_DIRECTORY);
    if create {
        fs::create_dir_all(&directory).map_err(|_| {
            "The image folder could not be created. Check storage permissions.".to_owned()
        })?;
    }
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| "The uploaded background is missing. Choose the picture again.".to_owned())?;
    if !metadata.file_type().is_dir() {
        return Err(
            "The image folder is unavailable. Check the app's storage permissions.".to_owned(),
        );
    }
    Ok(directory)
}

fn valid_file_name(file_name: &str) -> bool {
    let Some((hash, extension)) = file_name.split_once('.') else {
        return false;
    };
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && matches!(extension, "png" | "jpg" | "webp" | "gif")
}

fn content_file_name(bytes: &[u8], format: ImageFormat) -> String {
    format!("{:x}.{}", Sha256::digest(bytes), format.extension())
}

fn image_label(source: &Path) -> String {
    let label = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|character| !character.is_control())
        .take(80)
        .collect::<String>();
    let label = label.trim();
    if label.is_empty() {
        "Your image".to_owned()
    } else {
        label.to_owned()
    }
}

struct TemporaryImport(PathBuf);

impl Drop for TemporaryImport {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded_image(format: image::ImageFormat, width: u32, height: u32) -> Vec<u8> {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([24, 38, 60]),
        ));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn imported_image_survives_source_move() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("My wallpaper.png");
        let data_dir = directory.path().join("app-data");
        let bytes = encoded_image(image::ImageFormat::Png, 3, 2);
        fs::write(&source, &bytes).unwrap();

        let custom = import_image(&source, &data_dir).unwrap();
        assert_eq!(
            fs::read(&source).unwrap(),
            bytes,
            "import must preserve the source"
        );
        fs::rename(&source, directory.path().join("moved.png")).unwrap();

        let loaded = load_custom(&custom, &data_dir).unwrap();
        assert_eq!(
            loaded.bytes, bytes,
            "a saved background must survive a source move"
        );
        assert_eq!(loaded.format, ImageFormat::Png);
        assert_eq!(custom.label, "My wallpaper");
    }

    #[test]
    fn image_content_determines_png_jpeg_webp_and_gif_imports() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("wallpaper.unrelated-extension");
        let data_dir = directory.path().join("app-data");
        for (encoded_format, expected_format) in [
            (image::ImageFormat::Png, ImageFormat::Png),
            (image::ImageFormat::Jpeg, ImageFormat::Jpeg),
            (image::ImageFormat::WebP, ImageFormat::Webp),
            (image::ImageFormat::Gif, ImageFormat::Gif),
        ] {
            let bytes = encoded_image(encoded_format, 3, 2);
            fs::write(&source, &bytes).unwrap();
            let custom = import_image(&source, &data_dir).unwrap();
            let loaded = load_custom(&custom, &data_dir).unwrap();
            assert_eq!(loaded.format, expected_format);
            assert_eq!(
                loaded.bytes, bytes,
                "import must preserve the original image bytes"
            );
        }
    }

    #[test]
    fn corrupt_payload_is_rejected_without_damaging_the_previous_import() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("wallpaper.png");
        let data_dir = directory.path().join("app-data");
        let bytes = encoded_image(image::ImageFormat::Png, 3, 2);
        fs::write(&source, &bytes).unwrap();
        let original = import_image(&source, &data_dir).unwrap();
        // Keep the real PNG header, but truncate the compressed pixel payload.
        let idat = bytes.windows(4).position(|chunk| chunk == b"IDAT").unwrap();
        fs::write(&source, &bytes[..idat + 8]).unwrap();

        assert!(
            import_image(&source, &data_dir).is_err(),
            "a valid header is not a valid image"
        );
        assert_eq!(load_custom(&original, &data_dir).unwrap().bytes, bytes);
        assert_eq!(
            fs::read_dir(data_dir.join("backgrounds")).unwrap().count(),
            1
        );
    }

    #[test]
    fn oversized_files_are_rejected_before_import() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("oversized.png");
        let data_dir = directory.path().join("app-data");
        File::create(&source)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let error = import_image(&source, &data_dir).unwrap_err();
        assert!(
            error.contains("20 MB"),
            "the user should see the file-size limit: {error}"
        );
        assert!(
            !data_dir.exists(),
            "a rejected import must not create storage files"
        );
    }

    #[test]
    fn excessive_image_dimensions_are_rejected_before_import() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("too-wide.png");
        let data_dir = directory.path().join("app-data");
        fs::write(
            &source,
            encoded_image(image::ImageFormat::Png, MAX_DIMENSION + 1, 1),
        )
        .unwrap();
        let error = import_image(&source, &data_dir).unwrap_err();
        assert!(
            error.contains("8192"),
            "the user should see the image-size limit: {error}"
        );
        assert!(!data_dir.exists());
    }

    #[test]
    fn saved_metadata_cannot_load_an_external_path() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("app-data");
        let source = directory.path().join("outside.png");
        fs::write(&source, encoded_image(image::ImageFormat::Png, 3, 2)).unwrap();
        fs::create_dir_all(data_dir.join("backgrounds")).unwrap();

        for file_name in [
            "../../outside.png".to_owned(),
            source.to_string_lossy().into_owned(),
            r"..\..\outside.png".to_owned(),
        ] {
            let custom = CustomImage {
                file_name,
                label: "Outside".to_owned(),
            };
            assert!(
                load_custom(&custom, &data_dir).is_err(),
                "metadata must stay inside managed storage"
            );
        }
    }

    #[test]
    fn replaced_image_content_is_not_loaded_as_the_saved_upload() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("app-data");
        let source = directory.path().join("wallpaper.png");
        fs::write(&source, encoded_image(image::ImageFormat::Png, 3, 2)).unwrap();
        let custom = import_image(&source, &data_dir).unwrap();
        fs::write(
            data_dir.join("backgrounds").join(&custom.file_name),
            encoded_image(image::ImageFormat::Png, 4, 2),
        )
        .unwrap();
        assert!(
            load_custom(&custom, &data_dir).is_err(),
            "a changed managed file must be re-imported"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_managed_file_symlink_cannot_redirect_an_upload() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("app-data");
        let source = directory.path().join("outside.png");
        fs::write(&source, encoded_image(image::ImageFormat::Png, 3, 2)).unwrap();
        let custom = import_image(&source, &data_dir).unwrap();
        let managed = data_dir.join("backgrounds").join(&custom.file_name);
        fs::remove_file(&managed).unwrap();
        std::os::unix::fs::symlink(&source, &managed).unwrap();
        assert!(
            load_custom(&custom, &data_dir).is_err(),
            "a symlink is not a managed copy"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_managed_directory_symlink_cannot_redirect_an_import() {
        let directory = tempfile::tempdir().unwrap();
        let data_dir = directory.path().join("app-data");
        let outside = directory.path().join("outside");
        let source = directory.path().join("wallpaper.png");
        fs::write(&source, encoded_image(image::ImageFormat::Png, 3, 2)).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, data_dir.join("backgrounds")).unwrap();
        assert!(
            import_image(&source, &data_dir).is_err(),
            "a symlink must not redirect a managed import"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }
}
