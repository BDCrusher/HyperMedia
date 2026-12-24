//! A file being downloaded by HyperDownload, shown by DirectLook from the add-on's local stream. It travels as a "path" of its own
//! (DirectLook's messages carry paths): `hdstream:\<the stream's URL in hex>\<the file's name>`. The name gives the window its title
//! and the viewer the file's kind; the URL is where the bytes come from.

use std::path::{Path, PathBuf};

const PREFIX: &str = "hdstream:\\";

/// The path DirectLook is given for the stream at `url` of the file `name`.
pub fn path(url: &str, name: &str) -> PathBuf {
    let hex: String = url.bytes().map(|b| format!("{b:02x}")).collect();
    // (a name with a path separator in it keeps only its last part)
    let name = name.rsplit(['\\', '/']).next().unwrap_or(name);
    PathBuf::from(format!("{PREFIX}{hex}\\{name}"))
}

/// The stream's URL and the file's name, when `path` is one.
pub fn parse(path: &Path) -> Option<(String, String)> {
    let s = path.to_str()?.strip_prefix(PREFIX)?;
    let (hex, name) = s.split_once('\\')?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
    let url = String::from_utf8(bytes?).ok()?;
    // only the add-on's own stream on this machine
    url.starts_with("http://127.0.0.1:").then(|| (url, name.to_string()))
}


const NETWORK_PREFIX: &str = "netstream:\\";
const ADAPTIVE_PREFIX: &str = "adaptivehls:\\";

/// An explicitly opened network URL is kept separate from HyperDownload's loopback-only token.
pub fn network_path(value: &str) -> Option<PathBuf> {
    let url = value.trim();
    let uri = network_uri(url)?;
    let name = uri.path().rsplit('/').next().unwrap_or_default();
    let safe_name: String = name.chars().map(|c| {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }
    }).take(200).collect();
    let name = if safe_name.trim_matches('.').is_empty() { "Network media" } else { &safe_name };
    let hex: String = url.bytes().map(|byte| format!("{byte:02x}")).collect();
    Some(PathBuf::from(format!("{NETWORK_PREFIX}{hex}\\{name}")))
}

pub fn adaptive_path(value:&str)->Option<PathBuf> {
    let path=network_path(value)?;
    let text=path.to_str()?.strip_prefix(NETWORK_PREFIX)?;
    let (hex,name)=text.split_once('\\')?;
    let name=if name.eq_ignore_ascii_case("Network media") {"HLS stream"} else {name};
    let lower=name.to_ascii_lowercase();
    let name=if lower.ends_with(".m3u8") || lower.ends_with(".mpd") {name.to_owned()} else {format!("{name}.m3u8")};
    Some(PathBuf::from(format!("{ADAPTIVE_PREFIX}{hex}\\{name}")))
}

pub fn is_adaptive(path:&Path)->bool {path.to_str().is_some_and(|s|s.starts_with(ADAPTIVE_PREFIX))}

fn network_uri(value: &str) -> Option<ureq::http::Uri> {
    if value.is_empty() || value.len() > 8192 || value.contains(['\\', '#']) || value.chars().any(char::is_control) { return None; }
    let uri = value.parse::<ureq::http::Uri>().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.authority()?.as_str().contains('@') || uri.host().is_none_or(str::is_empty) {
        return None;
    }
    Some(uri)
}

pub fn is_network(path: &Path) -> bool {
    path.to_str().is_some_and(|path| path.starts_with(NETWORK_PREFIX) || path.starts_with(ADAPTIVE_PREFIX) || path.starts_with("netdevice:\\"))
}

pub fn is_media_device(path: &Path) -> bool {
    path.to_str().is_some_and(|path| path.starts_with("netdevice:\\"))
}

pub fn parse_network(path: &Path) -> Option<(String, String)> {
    let raw=path.to_str()?;
    let adaptive=is_adaptive(path);
    let (hex, _name) = raw.strip_prefix(if adaptive {ADAPTIVE_PREFIX} else {NETWORK_PREFIX})?.split_once('\\')?;
    if hex.len() > 16_384 || !hex.len().is_multiple_of(2) { return None; }
    let bytes: Option<Vec<u8>> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
    let url = String::from_utf8(bytes?).ok()?;
    // Rebuild and compare the original to reject spoofed filenames and malformed tokens.
    let canonical=if adaptive {adaptive_path(&url)} else {network_path(&url)}?;
    if canonical.as_os_str() != path.as_os_str() { return None; }
    Some((url, path.file_name()?.to_str()?.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_network_urls_have_safe_names_and_do_not_change_hyperdownload() {
        let url = "https://example.com/My%20Song.mp3?temporary_token=abc";
        let path = network_path(url).unwrap();
        assert_eq!(parse_network(&path), Some((url.into(), "My_20Song.mp3".into())));
        assert!(parse(&path).is_none());
        for invalid in ["file:///C:/test.mp3", "smb://host/share", "//host/file", "https://user:pass@host/file",
                        "https://host/a#tag", "https://host/a\\b", "https://host/a\nb"] {
            assert!(network_path(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn a_stream_travels_as_a_path_and_comes_back() {
        let url = "http://127.0.0.1:5123/api/torrents/3/stream/0?token=abc";
        let p = path(url, "Film (2026)/Film.mkv");
        assert_eq!(p.file_name().unwrap().to_string_lossy(), "Film.mkv");
        assert_eq!(parse(&p), Some((url.to_string(), "Film.mkv".to_string())));
        // a plain path is not one, nor a stream of another host
        assert_eq!(parse(Path::new(r"C:\Videos\a.mkv")), None);
        assert_eq!(parse(&path("http://example.com/a.mkv", "a.mkv")), None);
    }
}
