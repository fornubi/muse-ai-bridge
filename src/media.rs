use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64_STANDARD};
use uuid::Uuid;

/// Subdirectory of an account profile directory that holds media files
/// saved from muse.ai replies and user uploads.
pub const MEDIA_DIRECTORY_NAME: &str = "Media";

/// File extension for a media MIME type (no leading dot). Unknown types
/// fall back to the MIME subtype, or `bin` when that is not usable.
pub fn extension_for_mime(mime: &str) -> String {
    match mime {
        "image/png" => "png".to_string(),
        "image/jpeg" => "jpg".to_string(),
        "image/webp" => "webp".to_string(),
        "image/gif" => "gif".to_string(),
        "image/avif" => "avif".to_string(),
        "image/bmp" => "bmp".to_string(),
        "image/svg+xml" => "svg".to_string(),
        "audio/mpeg" => "mp3".to_string(),
        "audio/wav" | "audio/x-wav" => "wav".to_string(),
        "audio/ogg" => "ogg".to_string(),
        "audio/webm" => "webm".to_string(),
        "audio/mp4" => "m4a".to_string(),
        "video/mp4" => "mp4".to_string(),
        "video/webm" => "webm".to_string(),
        "video/quicktime" => "mov".to_string(),
        _ => {
            let subtype = mime
                .split('/')
                .nth(1)
                .unwrap_or("")
                .split(';')
                .next()
                .unwrap_or("");
            let cleaned: String = subtype
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .collect();
            if cleaned.is_empty() {
                "bin".to_string()
            } else {
                cleaned
            }
        }
    }
}

/// Response `Content-Type` for a stored media file extension.
pub fn content_type_for_extension(extension: &str) -> &str {
    match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// Split a `data:<mime>;base64,...` URL into its MIME type and bytes.
/// Anything else returns `None`.
pub fn decode_data_url(data_url: &str) -> Option<(String, Vec<u8>)> {
    let rest = data_url.strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(";base64,")?;
    if mime.is_empty() || payload.is_empty() {
        return None;
    }
    let bytes = BASE64_STANDARD.decode(payload).ok()?;
    Some((mime.to_string(), bytes))
}

/// Decoded byte size of a data URL without decoding it (base64 length
/// math); zero when the URL is not a base64 data URL.
pub fn decoded_size_of_data_url(data_url: &str) -> usize {
    let Some(rest) = data_url.strip_prefix("data:") else {
        return 0;
    };
    let Some((_, payload)) = rest.split_once(";base64,") else {
        return 0;
    };
    let padding = payload
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count();
    payload.len() / 4 * 3 - padding
}

/// Unique file name for one media item: random UUID plus the MIME
/// extension, so two identical turns never share a file.
pub fn media_file_name(mime: &str) -> String {
    format!("{}.{}", Uuid::new_v4().simple(), extension_for_mime(mime))
}

/// Profile directory relative to the bridge base dir, with forward
/// slashes (`profiles/<account>` or `profile`). `None` when the profile
/// directory is not under the base dir (file storage is then skipped).
pub fn profile_directory_relative(
    base_directory: &Path,
    profile_directory: &Path,
) -> Option<String> {
    let relative = profile_directory.strip_prefix(base_directory).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() { None } else { Some(text) }
}

/// Stored reference for a media file, relative to the bridge base dir
/// (`profiles/<account>/Media/<file>` or `profile/Media/<file>`).
pub fn media_reference(profile_directory_relative: &str, file_name: &str) -> String {
    format!("{profile_directory_relative}/{MEDIA_DIRECTORY_NAME}/{file_name}")
}

/// Write media bytes into an account Media directory (created on demand).
pub fn save_media_bytes(
    media_directory: &Path,
    file_name: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    std::fs::create_dir_all(media_directory)?;
    std::fs::write(media_directory.join(file_name), bytes)
}

/// Store one data URL media item as a file; returns its reference, or
/// `None` when anything fails (the caller keeps the inline data URL).
pub fn store_media_item_as_file(
    media_directory: &Path,
    profile_directory_relative: &str,
    data_url: &str,
) -> Option<String> {
    let (mime, bytes) = decode_data_url(data_url)?;
    let file_name = media_file_name(&mime);
    save_media_bytes(media_directory, &file_name, &bytes).ok()?;
    Some(media_reference(profile_directory_relative, &file_name))
}

/// Resolve a requested media reference to a real file, strictly inside
/// one account Media directory. Anything escaping it (traversal,
/// backslashes, absolute paths, other accounts, symlinks out) is refused.
pub fn resolve_media_file(
    base_directory: &Path,
    media_directory: &Path,
    requested: &str,
) -> Option<PathBuf> {
    if requested.is_empty() || requested.contains('\\') {
        return None;
    }
    if requested
        .split('/')
        .any(|segment| segment.is_empty() || segment == "..")
    {
        return None;
    }
    let canonical_media = media_directory.canonicalize().ok()?;
    let candidate = base_directory.join(requested);
    let canonical_candidate = candidate.canonicalize().ok()?;
    if !canonical_candidate.starts_with(&canonical_media) {
        return None;
    }
    if !canonical_candidate.is_file() {
        return None;
    }
    Some(canonical_candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_for_mime_maps_known_types_and_falls_back_to_subtype() {
        assert_eq!(extension_for_mime("image/png"), "png");
        assert_eq!(extension_for_mime("image/jpeg"), "jpg");
        assert_eq!(extension_for_mime("image/webp"), "webp");
        assert_eq!(extension_for_mime("audio/mpeg"), "mp3");
        assert_eq!(extension_for_mime("audio/webm"), "webm");
        assert_eq!(extension_for_mime("audio/mp4"), "m4a");
        assert_eq!(extension_for_mime("audio/ogg"), "ogg");
        assert_eq!(extension_for_mime("audio/wav"), "wav");
        assert_eq!(extension_for_mime("video/mp4"), "mp4");
        assert_eq!(extension_for_mime("image/x-custom"), "xcustom");
        assert_eq!(
            extension_for_mime("application/octet-stream"),
            "octetstream"
        );
        assert_eq!(extension_for_mime("weird"), "bin");
        assert_eq!(extension_for_mime(""), "bin");
    }

    #[test]
    fn content_type_for_extension_maps_known_types() {
        assert_eq!(content_type_for_extension("webp"), "image/webp");
        assert_eq!(content_type_for_extension("jpg"), "image/jpeg");
        assert_eq!(content_type_for_extension("mp3"), "audio/mpeg");
        assert_eq!(content_type_for_extension("mp4"), "video/mp4");
        assert_eq!(content_type_for_extension("WEBP"), "image/webp");
        assert_eq!(
            content_type_for_extension("bin"),
            "application/octet-stream"
        );
    }

    #[test]
    fn decode_data_url_accepts_base64_and_rejects_the_rest() {
        let (mime, bytes) = decode_data_url("data:image/png;base64,iVBORw0KGgo=").unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        assert!(decode_data_url("https://example.com/cat.png").is_none());
        assert!(decode_data_url("data:image/png,iVBORw0KGgo=").is_none());
        assert!(decode_data_url("data:;base64,AAA=").is_none());
        assert!(decode_data_url("data:image/png;base64,!!!not-base64!!!").is_none());
    }

    #[test]
    fn decoded_size_of_data_url_matches_decoded_bytes() {
        assert_eq!(
            decoded_size_of_data_url("data:image/png;base64,iVBORw0KGgo="),
            8
        );
        assert_eq!(decoded_size_of_data_url("data:image/png;base64,AAA="), 2);
        assert_eq!(decoded_size_of_data_url("data:image/png;base64,AAAA"), 3);
        assert_eq!(decoded_size_of_data_url("not-a-data-url"), 0);
        assert_eq!(decoded_size_of_data_url(""), 0);
    }

    #[test]
    fn media_file_name_is_a_uuid_with_the_mime_extension() {
        let first = media_file_name("image/webp");
        let second = media_file_name("image/webp");
        assert_ne!(first, second);
        assert!(first.ends_with(".webp"));
        let stem = first.trim_end_matches(".webp");
        assert_eq!(stem.len(), 32);
        assert!(stem.chars().all(|character| character.is_ascii_hexdigit()));
        assert_eq!(media_file_name("audio/mpeg").ends_with(".mp3"), true);
    }

    #[test]
    fn profile_directory_relative_uses_forward_slashes() {
        let base = Path::new("/tmp/bridge");
        assert_eq!(
            profile_directory_relative(base, &base.join("profiles").join("tes")),
            Some("profiles/tes".to_string())
        );
        assert_eq!(
            profile_directory_relative(base, &base.join("profile")),
            Some("profile".to_string())
        );
        assert_eq!(
            profile_directory_relative(base, Path::new("/elsewhere/profile")),
            None
        );
        assert_eq!(profile_directory_relative(base, base), None);
    }

    #[test]
    fn media_reference_keeps_the_account_media_path_shape() {
        assert_eq!(
            media_reference("profiles/syifarahmat.id", "abc.webp"),
            "profiles/syifarahmat.id/Media/abc.webp"
        );
        assert_eq!(
            media_reference("profile", "abc.webp"),
            "profile/Media/abc.webp"
        );
    }

    #[test]
    fn store_media_item_as_file_round_trips_bytes_and_rejects_bad_input() {
        let directory = tempfile::tempdir().unwrap();
        let media_directory = directory.path().join("Media");
        let reference = store_media_item_as_file(
            &media_directory,
            "profiles/tes",
            "data:image/png;base64,iVBORw0KGgo=",
        )
        .unwrap();
        assert!(reference.starts_with("profiles/tes/Media/"));
        assert!(reference.ends_with(".png"));
        let file_name = reference.rsplit('/').next().unwrap();
        assert_eq!(
            std::fs::read(media_directory.join(file_name)).unwrap(),
            vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        );
        assert!(
            store_media_item_as_file(
                &media_directory,
                "profiles/tes",
                "https://example.com/cat.png",
            )
            .is_none()
        );
    }

    #[test]
    fn resolve_media_file_serves_only_files_inside_the_media_directory() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        let media_directory = base.join("profiles").join("tes").join("Media");
        std::fs::create_dir_all(&media_directory).unwrap();
        std::fs::write(media_directory.join("abc.webp"), b"webp-bytes").unwrap();
        std::fs::write(base.join("secret.txt"), b"secret").unwrap();

        let found =
            resolve_media_file(base, &media_directory, "profiles/tes/Media/abc.webp").unwrap();
        assert_eq!(
            found,
            media_directory.join("abc.webp").canonicalize().unwrap()
        );

        assert!(
            resolve_media_file(base, &media_directory, "profiles/tes/Media/../secret.txt")
                .is_none()
        );
        assert!(
            resolve_media_file(base, &media_directory, "profiles/tes/Media/..\\secret.txt")
                .is_none()
        );
        assert!(
            resolve_media_file(base, &media_directory, "profiles/tes/Media//abc.webp").is_none()
        );
        assert!(resolve_media_file(base, &media_directory, "secret.txt").is_none());
        assert!(
            resolve_media_file(base, &media_directory, "profiles/lain/Media/abc.webp").is_none()
        );
        assert!(
            resolve_media_file(base, &media_directory, "profiles/tes/Media/tidak-ada.webp")
                .is_none()
        );
        assert!(resolve_media_file(base, &media_directory, "").is_none());
    }
}
