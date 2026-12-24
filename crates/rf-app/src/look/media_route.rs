use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(serde::Deserialize)]
struct MediaRoute {
    executable: PathBuf,
    state: PathBuf,
    instance: String,
}

// Only an explicitly paired installation has this companion file. Standalone
// and test copies keep their current state and use their own media executable.
pub(super) fn media_command() -> std::io::Result<Command> {
    let current = std::env::current_exe()?;
    let manifest = current.with_file_name("directlook-media-route.json");
    let mut command = Command::new(&current);
    let text = match std::fs::read_to_string(manifest) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(command),
        Err(err) => return Err(err),
    };
    let route: MediaRoute = serde_json::from_str(&text).map_err(std::io::Error::other)?;
    let local = |path: &Path| path.is_absolute() && !path.to_string_lossy().starts_with(r"\\");
    if !local(&route.executable) || !local(&route.state) ||
        !route.executable.file_name().is_some_and(|name| name.eq_ignore_ascii_case("directlook.exe")) ||
        route.instance.is_empty() || route.instance.len() > 96 ||
        !route.instance.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "The paired HyperMedia profile is invalid."));
    }
    if !route.executable.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "The paired HyperMedia build could not be found."));
    }
    command = Command::new(route.executable);
    if std::env::var_os("DIRECTLOOK_MEDIA_APPEARANCE_DIR").filter(|dir| !dir.is_empty()).is_none()
        && let Some(appearance) = crate::settings::app_dir()
    {
        command.env("DIRECTLOOK_MEDIA_APPEARANCE_DIR", appearance);
    }
    command.env("HYPERMEDIA_MODE","legacy-pair")
        .env("RUSTYFILES_CONFIG_DIR", route.state)
        .env("RUSTYFILES_LOOK_INSTANCE", route.instance)
        .env_remove("DIRECTLOOK_MEDIA_REFERENCE_STYLE");
    Ok(command)
}
