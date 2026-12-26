use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration,SystemTime};

use gpui_kit::*;

use crate::glass_watch::{self, PopupGlass};
use crate::settings::{self, BackdropPref, Settings, ThemePref};
use crate::theme::{self, Palette};
use crate::look::media_mode as mode;

use super::{MediaApp, reference_style};

type Stamp = (SystemTime, u64);

/// Mirrors RustyFiles v1.3.3 seasonal.rs: only a release-defined season is active.
/// No automatic recurrence next winter; an app update can set the next season.
fn seasonal_search_on(enabled: bool, date: (i32, u32, u32)) -> bool {
    enabled && (2026, 12, 10) <= date && date <= (2027, 1, 7)
}

pub(super) fn seasonal_search_enabled(cx: &App) -> bool {
    use chrono::Datelike as _;
    let day = chrono::Local::now().date_naive();
    !reference_style() && seasonal_search_on(
        cx.try_global::<Settings>().is_some_and(|settings| settings.seasonal_decor),
        (day.year(), day.month(), day.day()),
    )
}

/// Search frost adapted from RustyFiles v1.3.3 crates/rf-app/src/seasonal.rs
/// (MIT, copyright 2026 Özer Güzel / gelenmedya). Same cool, corner-faded
/// gradient and deterministic rime grains, constrained to this search field.
/// Draws only on existing UI frames, no mouse handlers, textures or timers.
pub(super) fn search_frost(radius: f32, dark: bool) -> AnyElement {
    let ice = if dark { hsla(198. / 360., 0.45, 0.86, 0.18) } else { hsla(200. / 360., 0.55, 0.97, 0.75) };
    let sheet = |angle: f32| {
        div().absolute().inset_0().rounded(px(radius))
            .bg(linear_gradient(angle, linear_color_stop(ice, 0.0), linear_color_stop(ice.opacity(0.0), 0.36)))
    };
    let grain = if dark { hsla(195. / 360., 0.40, 0.95, 1.0) } else { hsla(204. / 360., 0.35, 0.62, 1.0) };
    let strength = if dark { 0.60 } else { 0.50 };
    div().absolute().inset_0()
        .child(sheet(90.)).child(sheet(270.))
        .child(canvas(|_, _, _| (), move |bounds, _, window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            for (x, y, r, a) in frost_grains(w, h, radius) {
                // Fixed-size stack points instead of one small heap allocation per grain.
                let pts: [Point<Pixels>; 6] = std::array::from_fn(|k| {
                    let t = (k as f32 * 60.0).to_radians();
                    bounds.origin + point(px(x + t.cos() * r), px(y + t.sin() * r))
                });
                let mut b = PathBuilder::fill();
                b.add_polygon(&pts, true);
                if let Ok(path) = b.build() { window.paint_path(path, grain.opacity(strength * a)); }
            }
        }).absolute().inset_0()).into_any_element()
}

fn frost_grains(w: f32, h: f32, radius: f32) -> Vec<(f32, f32, f32, f32)> {
    if w < 8.0 || h < 8.0 { return Vec::new(); }
    let mut seed: u32 = 0x9E37_79B9;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed % 10_000) as f32 / 10_000.0
    };
    let depth = (2.5 * h).min(w * 0.45);
    let radius = radius.clamp(0.0, w.min(h) / 2.0);
    let mut out = Vec::with_capacity(140);
    for end in 0..2 {
        for _ in 0..70 {
            let d = next().powf(2.2) * depth;
            let y = 1.5 + next() * (h - 3.0);
            let x = if end == 0 { d + 1.0 } else { w - d - 1.0 };
            let cx = x.clamp(radius, w - radius);
            let cy = y.clamp(radius, h - radius);
            if (x - cx).powi(2) + (y - cy).powi(2) > (radius - 1.0).max(0.0).powi(2) + 0.01
                && !(x >= radius && x <= w - radius && y >= 1.0 && y <= h - 1.0) { continue; }
            let fade = 1.0 - d / depth;
            let size = 0.35 + next() * 0.75;
            out.push((x, y, size, fade * (0.35 + 0.65 * next())));
        }
    }
    out
}

#[cfg(test)]
mod seasonal_search_tests {
    use super::*;

    #[test]
    fn seasonal_search_follows_the_same_rustyfiles_switch_and_date_range() {
        for (date, active) in [
            ((2026,12,9),false), ((2026,12,10),true), ((2026,12,25),true),
            ((2027,1,7),true), ((2027,1,8),false), ((2027,12,25),false),
        ] {
            assert_eq!(seasonal_search_on(true,date),active);
            assert!(!seasonal_search_on(false,date));
        }
        let read = |text| Settings::parse_lenient_pub(text).unwrap().seasonal_decor;
        assert!(!read(""));
        assert!(!read("seasonal_decor = false"));
        assert!(read("seasonal_decor = true\nseasonal_decor_no_dock = true"));
        assert!(!read("seasonal_decor = \"yes\""));
    }

    #[test]
    fn seasonal_search_frost_is_static_and_leaves_the_middle_clear() {
        let grains = frost_grains(240.0,32.0,6.0);
        assert_eq!(grains,frost_grains(240.0,32.0,6.0));
        assert!(grains.len()>60);
        assert!(grains.iter().all(|&(x,y,r,a)| x>0.0 && x<240.0 && y>0.0 && y<32.0 && r>0.0 && (0.0..=1.0).contains(&a)));
        assert!(grains.iter().all(|&(x,_,_,_)| x<96.0 || x>144.0));
        assert!(frost_grains(4.0,32.0,6.0).is_empty());
        assert!(!frost_grains(15.0,32.0,16.0).is_empty());
    }
}


#[derive(Default)]
pub(super) struct Appearance {
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
    theme_file: Option<PathBuf>,
    theme_stamp: Option<Stamp>,
    theme_watch: Option<Task<()>>,
    host_stamp: Option<Stamp>,
    host_watch: Option<Task<()>>,
    backdrop: Option<(WindowBackgroundAppearance, WindowAppearance)>,
    dark_frame: Option<(bool, WindowAppearance)>,
    glass_dark: Option<bool>,
    glass_visible: bool,
    glass: Option<PopupGlass>,
    glass_watch: Option<Task<()>>,
    activation: Option<Subscription>,
    reload: Option<Task<()>>,
    pending_reload: bool,
    watch: Option<Task<()>>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let file = std::fs::metadata(path).ok()?;
    Some((file.modified().ok()?, file.len()))
}

fn palette_file(settings:&Settings, source:&Path)->Option<PathBuf> {
    let name=&settings.theme_folder;
    if name.is_empty() || name.contains(['/', '\\', ':']) || name=="." || name==".." {return None;}
    Some(source.parent()?.join("themes").join(name).join("theme.toml"))
}

#[derive(serde::Deserialize)]
struct LookFile {
    version:u32,
    theme:Option<String>,
    language:Option<String>,
    accent:Option<String>,
    font:Option<String>,
    text_percent:Option<u16>,
    material:Option<String>,
    glass:Option<LookGlass>,
    colors:Option<std::collections::BTreeMap<String,String>>,
}
#[derive(serde::Deserialize)]
struct LookGlass { frost:u8,tint:u8,refraction:u8,saturation:u8,surface:u8 }
struct LookValues { settings:Settings, colors:Option<std::collections::BTreeMap<String,String>> }
fn host_settings_file()->Option<PathBuf>{mode::host_profile().map(|p|p.join("settings.toml"))}
fn theme_value(value:&str)->Option<ThemePref>{match value{
    "system"=>Some(ThemePref::System),"light"=>Some(ThemePref::Light),"dark"=>Some(ThemePref::Dark),"black"=>Some(ThemePref::Black),_=>None}}
fn language(value:&str)->crate::i18n::Lang{
    let lang=crate::i18n::Lang::from_code(value);
    if lang==crate::i18n::Lang::System&&value!="system"{crate::i18n::Lang::En}else{lang}
}
fn material(value:&str)->Option<BackdropPref>{match value{
    "mica"=>Some(BackdropPref::Mica),"mica_alt"=>Some(BackdropPref::MicaAlt),"acrylic"=>Some(BackdropPref::Acrylic),
    "solid"=>Some(BackdropPref::Solid),"glass"=>Some(BackdropPref::Glass),_=>None}}
fn read_json(path:&Path)->Option<LookFile>{
    // Refuse pathological input; source is a small local metadata file.
    use std::io::Read;
    let mut bytes=Vec::new();
    std::fs::File::open(path).ok()?.take(128*1024+1).read_to_end(&mut bytes).ok()?;
    if bytes.len()>128*1024{return None;}
    serde_json::from_slice::<LookFile>(&bytes).ok().filter(|v|v.version==1)
}
fn host_fallback()->Settings {
    let mut s=host_settings_file().as_deref().and_then(Settings::load_readonly_at).unwrap_or_default();
    if let Some(theme)=mode::fallback_theme().and_then(theme_value){s.theme=theme;}
    if let Some(lang)=mode::fallback_lang(){s.language=language(lang);}
    s
}
fn merge_look(mut s:Settings,look:LookFile)->LookValues{
    if let Some(v)=look.theme.as_deref().and_then(theme_value){s.theme=v;}
    if let Some(v)=look.language.as_deref(){s.language=language(v);}
    if let Some(v)=look.accent.filter(|v|v.len()==7&&crate::themes::parse_hex(v).is_some()){s.accent_color=v;}
    if let Some(v)=look.font.filter(|v|!v.is_empty()&&v.len()<256&&!v.contains(['\n','\r'])){s.font=Some(v);}
    if let Some(v)=look.text_percent{s.text_percent=v.clamp(75,125);}
    if let Some(v)=look.material.as_deref().and_then(material){s.backdrop=v;}
    if s.backdrop==BackdropPref::Solid{s.solid_cleartype=true;}
    if let Some(v)=look.glass{s.hg_frost=v.frost.min(100);s.hg_tint=v.tint.min(100);s.hg_refraction=v.refraction.min(100);s.hg_saturation=v.saturation.min(100);s.hg_surface=v.surface.min(100);}
    // JSON colors are authoritative. Legacy supplemental settings provide
    // seasonal decoration, popup material, animation and optional overlays.
    LookValues{settings:s,colors:look.colors}
}
#[cfg(test)]
mod look_tests{
 use super::*;
 #[test]fn official_resolved_fields_override_supplemental(){
  let json=r##"{"version":1,"theme":"dark","theme_setting":"system","language":"en","accent":"#29F7FF","font":"Segoe UI Variable Text","text_percent":112,"material":"glass","glass":{"frost":45,"tint":65,"refraction":10,"saturation":80,"surface":90},"colors":{"window":"#20202066","card":"#2C2C2C"},"future":true}"##;
  let look:LookFile=serde_json::from_str(json).unwrap();
  assert_eq!(look.version,1);
  let values=merge_look(Settings{theme:ThemePref::Light,seasonal_decor:true,..Default::default()},look);
  assert_eq!(values.settings.theme,ThemePref::Dark);
  assert_eq!(values.settings.backdrop,BackdropPref::Glass);
  assert_eq!(values.settings.accent_color,"#29F7FF");
  assert_eq!(values.settings.font.as_deref(),Some("Segoe UI Variable Text"));
  assert_eq!(values.settings.text_percent,112);
  assert_eq!(values.settings.hg_surface,90);
  assert!(values.settings.seasonal_decor);
  assert_eq!(values.colors.unwrap().get("window").map(String::as_str),Some("#20202066"));
 }
 #[test]fn unknown_language_and_material_are_safe(){
  assert_eq!(language("made-up"),crate::i18n::Lang::En);
  assert_eq!(material("invalid"),None);
  assert_eq!(theme_value("invalid"),None);
  let look:LookFile=serde_json::from_str(r#"{"version":1,"material":"solid","text_percent":65535}"#).unwrap();
  let applied=merge_look(Settings::default(),look).settings;
  assert!(applied.solid_cleartype);
  assert_eq!(applied.text_percent,125);
 }
}
fn read_appearance(path:&Path)->Option<LookValues>{
    if mode::official_addon(){if !path.exists(){Some(LookValues{settings:host_fallback(),colors:None})}else{read_json(path).map(|look|merge_look(host_fallback(),look))}}
    else {Settings::load_readonly_at(path).map(|settings|LookValues{settings,colors:None})}
}
fn apply(values: LookValues, source: Option<&Path>, cx: &mut App) {
    let LookValues{settings,colors}=values;
    crate::themes::follow_addon(colors.as_ref());
    // DirectLook does not run the file manager startup, but shares localized views.
    crate::i18n::set(settings.language);
    settings.apply_appearance();
    let themes = if mode::official_addon(){mode::host_profile().map(|p|p.join("themes"))}else{source.and_then(Path::parent).map(|dir|dir.join("themes"))};
    crate::themes::set_from(&settings.theme_folder, themes.as_deref());
    log::info!("DirectLook appearance: {:?}, {:?}, popup {:?}", settings.theme, settings.backdrop, settings.menu_material);
    cx.set_global(settings);
    settings::apply_component_theme(cx);
    // Component-backed buttons, inputs and popovers use the same chosen colors
    // as the native media surfaces; do not leave the toolkit's default blue.
    use gpui_kit::component::theme::Theme;
    let black=cx.global::<Settings>().theme==ThemePref::Black;
    Theme::update(cx,|t|{
        let mut p=if black{Palette::black()}else if t.mode.is_dark(){Palette::dark()}else{Palette::light()};
        crate::themes::apply(&mut p);
        crate::themes::apply_addon(&mut p);
        t.foreground=p.text;t.muted_foreground=p.text_secondary;t.border=p.border;
        t.primary=p.accent;t.primary_foreground=p.accent_text;
        t.button_primary=p.accent;t.button_primary_foreground=p.accent_text;
        t.button=p.card_bg;t.button_foreground=p.text;
        t.button_hover=p.hover;t.button_active=p.pressed;
        t.popover=p.card_bg;t.popover_foreground=p.text;
        t.selection=p.selection;t.list_hover=p.hover;t.list_active=p.selection;
        t.danger=p.danger;
    });
}

impl Appearance {
    /// The launcher can supply a source independent of DirectLook's own state directory.
    pub(super) fn load(cx: &mut App) -> Self {
        if reference_style() {
            apply(LookValues{settings:Settings { theme: ThemePref::Dark, ..Default::default() },colors:None}, None, cx);
            return Self::default();
        }
        let path=if mode::official_addon(){mode::look_file().map(Path::to_owned)}
            else if !mode::standalone(){host_settings_file()}
            else{std::env::var_os("HYPERMEDIA_TEST_APPEARANCE_DIR").filter(|v|!v.is_empty()).map(PathBuf::from).map(|p|p.join("settings.toml")).or_else(settings::path)};
        let (values,saved_stamp)=path.as_deref().and_then(|path|{
            let saved_stamp=stamp(path)?;
            Some((read_appearance(path)?,Some(saved_stamp)))
        }).unwrap_or_else(||(LookValues{settings:if mode::official_addon(){host_fallback()}else{Settings::default()},colors:None},None));
        let palette_source=if mode::official_addon(){host_settings_file()}else{path.clone()};
        let theme_file=palette_source.as_deref().and_then(|p|palette_file(&values.settings,p));
        let theme_stamp=theme_file.as_deref().and_then(stamp);
        let host_stamp=host_settings_file().as_deref().and_then(stamp);
        apply(values,path.as_deref(),cx);
        Self{path,stamp:saved_stamp,theme_file,theme_stamp,host_stamp,..Default::default()}
    }

    pub(super) fn observe(&mut self, window: &mut Window, cx: &mut Context<MediaApp>) {
        self.watch_palette(cx);
        if mode::official_addon(){self.watch_host(cx);}
        let Some(path) = self.path.as_ref() else { return; };
        self.activation = Some(cx.observe_window_activation(window, |media, window, cx| {
            if window.is_window_active() && !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx) {
                media.appearance.request_reload(cx);
            }
        }));

        // RustyFiles saves settings by replacing the file. Watch its parent
        // and filter for that filename; library updates do not trigger a reload.
        let Some(dir) = path.parent() else { return; };
        let Some(filename) = path.file_name().and_then(|name| name.to_str()).map(str::to_owned) else { return; };
        let (tx, mut rx) = futures::channel::mpsc::channel(1);
        let tx = Arc::new(Mutex::new(tx));
        let Ok(watch) = rf_win::watch::watch_dir_changes(dir, Duration::from_millis(130), move |changed| {
            if (changed.rescan || changed.names.iter().any(|name| name.eq_ignore_ascii_case(&filename)))
                && let Ok(mut tx) = tx.lock()
            {
                let _ = tx.try_send(());
            }
        }) else { return; };
        self.watch = Some(cx.spawn(async move |media,cx| {
            use futures::StreamExt as _;
            let _watch = watch;
            while rx.next().await.is_some() {
                if media.update(cx, |media,cx| {
                    media.appearance.request_reload(cx);
                }).is_err() { break; }
            }
        }));
    }

    fn watch_host(&mut self,cx:&mut Context<MediaApp>){
        let Some(path)=host_settings_file()else{return};
        let Some(dir)=path.parent()else{return};
        let (tx,mut rx)=futures::channel::mpsc::channel(1);
        let tx=Arc::new(Mutex::new(tx));
        let Ok(watch)=rf_win::watch::watch_dir_changes(dir,Duration::from_millis(130),move |changed|{
            if (changed.rescan||changed.names.iter().any(|n|n.eq_ignore_ascii_case("settings.toml")))
              && let Ok(mut tx)=tx.lock(){let _=tx.try_send(());}
        })else{return};
        self.host_watch=Some(cx.spawn(async move|media,cx|{
            use futures::StreamExt as _;
            let _watch=watch;
            while rx.next().await.is_some(){if media.update(cx,|media,cx|media.appearance.request_reload(cx)).is_err(){break;}}
        }));
    }

    /// Standalone edits only its own settings path. Do not use settings::update:
    /// that function also sends File Manager IPC and applies dock/background state.
    pub(super) fn edit_own(&mut self, f:impl FnOnce(&mut Settings),cx:&mut Context<MediaApp>){
        if !mode::standalone(){return;}
        let mut settings=cx.global::<Settings>().clone();
        f(&mut settings);
        settings.save();
        let path=settings::path();
        self.path=path.clone();
        self.stamp=path.as_deref().and_then(stamp);
        self.theme_file=path.as_deref().and_then(|p|palette_file(&settings,p));
        self.theme_stamp=self.theme_file.as_deref().and_then(stamp);
        self.watch_palette(cx);
        apply(LookValues{settings,colors:None},path.as_deref(),cx);
        cx.refresh_windows();
        cx.notify();
    }

    fn watch_palette(&mut self,cx:&mut Context<MediaApp>) {
        self.theme_watch=None;
        let Some(dir)=self.theme_file.as_deref().and_then(Path::parent) else {return;};
        let (tx,mut rx)=futures::channel::mpsc::channel(1);
        let tx=Arc::new(Mutex::new(tx));
        let Ok(watch)=rf_win::watch::watch_dir_changes(dir,Duration::from_millis(130),move |changed|{
            if (changed.rescan || changed.names.iter().any(|n|n.eq_ignore_ascii_case("theme.toml")))
                && let Ok(mut tx)=tx.lock() {let _=tx.try_send(());}
        }) else {return;};
        self.theme_watch=Some(cx.spawn(async move |media,cx|{
            use futures::StreamExt as _;
            let _watch=watch;
            while rx.next().await.is_some() {
                if media.update(cx,|media,cx|media.appearance.request_reload(cx)).is_err(){break;}
            }
        }));
    }

    fn request_reload(&mut self, cx: &mut Context<MediaApp>) {
        self.pending_reload = true;
        if !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx) { self.reload(cx); }
    }

    fn reload(&mut self, cx: &mut Context<MediaApp>) {
        if self.reload.is_some() {
            return;
        }
        let Some(path) = self.path.clone() else { return };
        self.pending_reload = false;
        let previous = self.stamp;
        let selected_theme=self.theme_file.clone();
        let prior_theme_stamp=self.theme_stamp;
        let host_previous=self.host_stamp;
        self.reload = Some(cx.spawn(async move |media, cx| {
            let (path, new) = cx.background_executor().spawn(async move {
                let current=stamp(&path);
                let palette_changed=selected_theme.as_deref().and_then(stamp)!=prior_theme_stamp;
                let host_current=host_settings_file().as_deref().and_then(stamp);
                let changed=current!=previous||palette_changed||host_current!=host_previous;
                let update=changed.then(||{
                    let values=read_appearance(&path)?;
                    let source=if mode::official_addon(){host_settings_file()}else{Some(path.clone())};
                    let file=source.as_deref().and_then(|p|palette_file(&values.settings,p));
                    let file_stamp=file.as_deref().and_then(stamp);
                    Some((values,current,file,file_stamp,host_current))
                }).flatten();
                (path, update)
            }).await;
            let _ = media.update(cx, |media, cx| {
                media.appearance.reload = None;
                if crate::fluent_menu::is_open(cx) || crate::flyout::is_open(cx) {
                    media.appearance.pending_reload |= new.is_some();
                    return;
                }
                if let Some((values, stamp, file, file_stamp,host_stamp)) = new {
                    let changed=media.appearance.theme_file!=file;
                    media.appearance.stamp=stamp;
                    media.appearance.host_stamp=host_stamp;
                    media.appearance.theme_file=file;
                    media.appearance.theme_stamp=file_stamp;
                    if changed {media.appearance.watch_palette(cx);}
                    apply(values, Some(&path), cx);
                    cx.refresh_windows();
                    cx.notify();
                }
                if media.appearance.pending_reload { media.appearance.reload(cx); }
            });
        }));
    }

    /// Follow the same optional palette overlays as the RustyFiles workspace.
    pub(super) fn backdrop_layers(p: &Palette, cx: &App) -> Vec<AnyElement> {
        if reference_style() {
            return Vec::new();
        }
        let settings = cx.global::<Settings>();
        let mut layers = Vec::new();
        if let Some(tint) = settings.tint {
            let mut color: Hsla = rgb(tint).into();
            color.a = if p.dark { 0.22 } else { 0.16 };
            layers.push(div().absolute().inset_0().bg(color).into_any_element());
        }
        if let Some(path) = &settings.background_image {
            layers.push(img(path.clone())
                .absolute().inset_0().size_full().object_fit(ObjectFit::Cover)
                .opacity(settings.background_opacity.clamp(0.05, 0.6)).into_any_element());
        }
        layers
    }

    pub(super) fn palette(&mut self, window: &mut Window, cx: &mut Context<MediaApp>) -> Palette {
        use WindowBackgroundAppearance::{Opaque, Transparent};
        if self.pending_reload && !crate::fluent_menu::is_open(cx) && !crate::flyout::is_open(cx) {
            self.reload(cx);
        }
        let settings = cx.global::<Settings>();
        let rem=crate::settings::rem_for(settings.text_percent);
        if f32::from(window.rem_size())!=rem{window.set_rem_size(px(rem));}
        let black = settings.theme == ThemePref::Black;
        let backdrop = if black { BackdropPref::Solid } else { settings.backdrop_in_use() };
        let wants_glass = !reference_style() && backdrop == BackdropPref::Glass;
        let material = window_material(settings);
        let hwnd = crate::look::window::hwnd_of(window);
        let os_appearance = window.appearance();
        let dark = Palette::for_window(window).dark;
        if wants_glass && self.glass_dark != Some(dark) {
            drop(self.glass.take());
            self.glass = Some(PopupGlass::start_panel(hwnd, dark));
            self.glass_dark = Some(dark);
            self.glass_watch = Some(glass_watch::watch(cx, |media: &mut MediaApp| media.appearance.glass.as_mut()));
        } else if !wants_glass && self.glass.is_some() {
            self.glass = None;
            self.glass_dark = None;
            self.glass_watch = None;
        }
        let visible = self.glass.as_ref().is_some_and(|glass| !glass.fallback());
        if visible != self.glass_visible {
            self.glass_visible = visible;
            crate::glass::set_shown(hwnd, visible);
        }
        let material = if visible { Transparent } else { material };
        if self.backdrop != Some((material, os_appearance)) {
            window.set_background_appearance(material);
            rf_win::window::set_system_corners(hwnd);
            log::info!("DirectLook window backdrop: {material:?}");
            self.backdrop = Some((material, os_appearance));
        }
        if self.dark_frame != Some((dark, os_appearance)) {
            rf_win::window::set_dark_mode(hwnd, dark);
            self.dark_frame = Some((dark, os_appearance));
        }
        let mut palette = Palette::for_window(window);
        if material == Opaque && !black {
            if mode::official_addon() {
                // The host sends translucent washes, even for Solid. With no
                // compositor material behind them the renderer clears white;
                // provide the host's own RGB as the opaque base, then leave all
                // child washes (content, sidebar, etc.) unchanged.
                palette.window_bg.a = 1.0;
            } else {
                palette = palette.matte();
            }
        }
        palette
    }
}


/// Native RustyFiles backdrop, with Mica as the safe fallback for a window
/// that does not own a HyperGlass presentation (such as the projector).
pub(super) fn window_material(settings: &Settings) -> WindowBackgroundAppearance {
    use WindowBackgroundAppearance::{Blurred, MicaAltBackdrop, MicaBackdrop, Opaque};
    if reference_style() { return Opaque; }
    let backdrop = if settings.theme == ThemePref::Black { BackdropPref::Solid } else { settings.backdrop_in_use() };
    theme::main_window_material(match backdrop {
        BackdropPref::Glass if mode::official_addon()=>Blurred,
        BackdropPref::Mica | BackdropPref::Glass => MicaBackdrop,
        BackdropPref::MicaAlt => MicaAltBackdrop,
        BackdropPref::Acrylic => Blurred,
        BackdropPref::Solid if settings.solid_cleartype => Opaque,
        BackdropPref::Solid => MicaBackdrop,
    })
}
