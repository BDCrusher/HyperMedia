//! One executable, explicit launch context. The gallery's look ABI is read-only;
//! media library and own appearance never write into the host profile.
use std::{ffi::{OsStr,OsString},path::{Path,PathBuf},sync::OnceLock};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) enum Kind { Standalone, Addon, LegacyPair }
struct Launch {
    kind:Kind,
    state:PathBuf,
    look:Option<PathBuf>,
    host_profile:Option<PathBuf>,
    fallback_theme:Option<String>,
    fallback_lang:Option<String>,
}
static LAUNCH:OnceLock<Launch>=OnceLock::new();

fn name_is(path:&Path,name:&str)->bool{path.file_name().is_some_and(|s|s.eq_ignore_ascii_case(name))}
pub(super) fn branded(exe:&Path)->bool{name_is(exe,"hypermedia.exe")||name_is(exe,"HyperMedia Player.exe")}
fn version_name(path:&Path)->bool{
    path.file_name().and_then(OsStr::to_str).is_some_and(|s|!s.is_empty()&&s.bytes().all(|b|b.is_ascii_digit()||b==b'.')&&s.bytes().any(|b|b.is_ascii_digit()))
}
/// Official install layout, not a substring test or the presence of RustyFiles
/// elsewhere on the PC. installed.json is the gallery's installation record.
fn addon_root(exe:&Path)->Option<PathBuf>{
    if !name_is(exe,"hypermedia.exe"){return None;}
    let version=exe.parent()?;
    let id=version.parent()?;
    let root=id.parent()?;
    (version_name(version)&&name_is(id,"hypermedia")&&(name_is(root,"rustyfiles-addons")||name_is(root,"addons"))&&
       (id.join("installed.json").is_file()||root.join("look.json").is_file())).then(||root.to_owned())
}
fn local_absolute(p:&Path)->bool{p.is_absolute()&&!p.to_string_lossy().starts_with(r"\")}
fn same_path(a:&Path,b:&Path)->bool{
    let a=a.canonicalize().unwrap_or_else(|_|a.to_owned());
    let b=b.canonicalize().unwrap_or_else(|_|b.to_owned());
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}
fn env_path(key:&str)->Option<PathBuf>{std::env::var_os(key).filter(|s|!s.is_empty()).map(PathBuf::from).filter(|p|local_absolute(p))}
fn argument(args:&[OsString],flag:&str)->Option<String>{
    args.windows(2).find(|w|w[0]==OsStr::new(flag)).and_then(|w|w[1].to_str()).filter(|s|!s.starts_with("--")).map(str::to_owned)
}
fn has(args:&[OsString],flag:&str)->bool{args.iter().any(|a|a==OsStr::new(flag))}
fn choose(explicit_standalone:bool,explicit_addon:bool,legacy:bool,look:bool,installed:bool)->Kind{
    if explicit_standalone{Kind::Standalone}else if explicit_addon||look||installed{Kind::Addon}
    else if legacy{Kind::LegacyPair}else{Kind::Standalone}
}
pub(super) fn begin(exe:&Path,args:&[OsString]){
    let root=addon_root(exe);
    let look_env=env_path("RUSTYFILES_LOOK").filter(|p|name_is(p,"look.json"));
    let kind=choose(has(args,"--standalone"),has(args,"--addon"),
        std::env::var_os("HYPERMEDIA_MODE").as_deref()==Some(OsStr::new("legacy-pair")),
        look_env.is_some(),root.is_some());
    let config=dirs::config_dir().unwrap_or_else(std::env::temp_dir);
    let host_default=config.join("rustyfiles");
    let existing_media=env_path("RUSTYFILES_CONFIG_DIR");
    let mut host_profile=None;
    let mut look=None;
    let state=match kind{
        Kind::Standalone=>{
            // Existing standalone launchers and test profiles already point at
            // dedicated media state. Never reuse the actual file-manager root.
            let legacy=has(args,"--media").then_some(existing_media.clone()).flatten().filter(|p|!same_path(p,&host_default));
            let packaged=exe.with_file_name("build.json").is_file().then(||exe.parent().and_then(Path::parent).map(|p|p.join(r"media-ui\format-support\state"))).flatten();
            env_path("HYPERMEDIA_PROFILE").or(legacy).or(packaged).filter(|p|!same_path(p,&host_default)).unwrap_or_else(||config.join("HyperMedia"))
        }
        Kind::LegacyPair=>{
            host_profile=env_path("DIRECTLOOK_MEDIA_APPEARANCE_DIR").or(Some(host_default));
            existing_media.filter(|p|!host_profile.as_deref().is_some_and(|h|same_path(p,h))).unwrap_or_else(||config.join("HyperMedia").join("Paired"))
        }
        Kind::Addon=>{
            look=look_env.or_else(||root.as_ref().map(|p|p.join("look.json")))
                .or_else(||existing_media.as_ref().map(|p|p.join("addons").join("look.json")))
                .or_else(||dirs::data_local_dir().map(|p|p.join("rustyfiles-addons").join("look.json")));
            // Portable/testing host source settings are adjacent to its addons
            // folder. The installed gallery uses the normal roaming profile.
            host_profile=look.as_deref().and_then(Path::parent).filter(|p|name_is(p,"addons")).and_then(Path::parent).map(Path::to_owned)
                .or_else(||existing_media.clone()).or(Some(host_default));
            if let Some(p)=look.as_deref().and_then(Path::parent).filter(|p|name_is(p,"addons")).and_then(Path::parent){
                p.join("hypermedia-data")
            }else{config.join("HyperMedia").join("Add-on")}
        }
    };
    // Only create our dedicated state directory, never a host settings file.
    let _=std::fs::create_dir_all(&state);
    // Before the application creates any worker threads. Some reused low-level
    // media and IPC helpers still obtain this setting directly from the process.
    // This changes only our process environment, not Windows/user settings.
    unsafe{std::env::set_var("RUSTYFILES_CONFIG_DIR",&state);}
    let _=LAUNCH.set(Launch{kind,state,look,host_profile,fallback_theme:argument(args,"--theme"),fallback_lang:argument(args,"--lang")});
}
pub(crate) fn state_dir()->Option<&'static Path>{LAUNCH.get().map(|l|l.state.as_path())}
pub(crate) fn standalone()->bool{LAUNCH.get().is_none_or(|l|l.kind==Kind::Standalone)}
pub(crate) fn official_addon()->bool{LAUNCH.get().is_some_and(|l|l.kind==Kind::Addon)}
pub(crate) fn look_file()->Option<&'static Path>{LAUNCH.get().and_then(|l|l.look.as_deref())}
pub(crate) fn host_profile()->Option<&'static Path>{LAUNCH.get().and_then(|l|l.host_profile.as_deref())}
pub(crate) fn fallback_theme()->Option<&'static str>{LAUNCH.get().and_then(|l|l.fallback_theme.as_deref())}
pub(crate) fn fallback_lang()->Option<&'static str>{LAUNCH.get().and_then(|l|l.fallback_lang.as_deref())}
pub(super) fn media_args(args:&[OsString])->Vec<PathBuf>{
    let mut paths=Vec::new();let mut skip=false;
    for a in args{
        if skip{skip=false;continue;}
        if a==OsStr::new("--theme")||a==OsStr::new("--lang"){skip=true;continue;}
        if a.to_string_lossy().starts_with("--"){continue;}
        let p=PathBuf::from(a);
        // A future gallery option's value is not a media path. Only existing
        // filesystem arguments are handed off; unknown options are quiet.
        if p.exists(){paths.push(p);}
    }
    paths
}
pub(super) fn instance_suffix()->String{
    use std::hash::{Hash,Hasher};
    let mut h=std::collections::hash_map::DefaultHasher::new();
    state_dir().hash(&mut h);
    format!("{}-{:016x}",if standalone(){"standalone"}else{"addon"},h.finish())
}
#[cfg(test)]
mod tests{
 use super::*;
 #[test]fn explicit_mode_precedence(){
  assert_eq!(choose(true,true,true,true,true),Kind::Standalone);
  assert_eq!(choose(false,false,false,true,false),Kind::Addon);
  assert_eq!(choose(false,false,false,false,true),Kind::Addon);
  assert_eq!(choose(false,false,true,false,false),Kind::LegacyPair);
  assert_eq!(choose(false,false,false,false,false),Kind::Standalone);
 }
 #[test]fn gallery_layout_requires_exact_names_and_record(){
  let base=std::env::temp_dir().join(format!("hm-mode-{}",std::process::id()));
  let root=base.join("addons");let version=root.join("hypermedia").join("1.0.0");
  std::fs::create_dir_all(&version).unwrap();
  let exe=version.join("hypermedia.exe");
  assert!(addon_root(&exe).is_none());
  std::fs::write(root.join("hypermedia").join("installed.json"),"{}").unwrap();
  assert_eq!(addon_root(&exe),Some(root.clone()));
  assert!(addon_root(&version.join("directlook.exe")).is_none());
  assert!(addon_root(&root.join("other").join("1.0.0").join("hypermedia.exe")).is_none());
  std::fs::remove_dir_all(base).unwrap();
 }
}
