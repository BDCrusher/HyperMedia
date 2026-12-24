use gpui_kit::*;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Sizable, v_flex};
use gpui_kit::component::button::{Button,ButtonVariants};
use crate::{settings::{Settings,ThemePref,BackdropPref,MenuMaterial,AnimPref},theme::Palette,select_box::{select_box,Choice}};
use crate::settings_view::{card,section};
use super::MediaApp;

// Standalone-only controls. Never call Settings::update (it also updates the
// file-manager processes). The shared Appearance editor only saves our profile.
fn options<T:Clone+PartialEq+'static>(id:&'static str,p:&Palette,current:T,
 values:Vec<(T,String)>,set:fn(&mut Settings,T),cx:&mut Context<MediaApp>)->AnyElement {
    let label=values.iter().find(|(v,_)|v==&current).map(|(_,s)|s.clone()).unwrap_or_else(||"Custom".into());
    let weak=cx.weak_entity();
    select_box(id,p,label,move |_| values.iter().map(|(v,label)|{
        let value=v.clone();let app=weak.clone();
        Choice::new(label.clone(),v==&current,move |_,cx|{
            let _=app.update(cx,|app,cx|{
                let v=value.clone();
                app.appearance.edit_own(|s|set(s,v),cx);
            });
        })
    }).collect())
}
fn labels<T>(values:impl IntoIterator<Item=(T,&'static str)>)->Vec<(T,String)>{
    values.into_iter().map(|(v,s)|(v,s.into())).collect()
}
impl MediaApp{
 pub(super) fn theme_settings(&self,p:Palette,cx:&mut Context<Self>)->Div{
    if !crate::look::media_mode::standalone(){return v_flex();}
    let s=cx.global::<Settings>().clone();
    let mut panel=v_flex().gap_2().child(section(&p,"Theme"));
    let theme=options("media-theme",&p,s.theme,labels([
        (ThemePref::System,"System"),(ThemePref::Light,"Light"),(ThemePref::Dark,"Dark"),(ThemePref::Black,"Black (OLED)")]),|s,v|s.theme=v,cx);
    panel=panel.child(card(&p,L::SunMoon,"Theme",Some("Choose your own appearance independent of other apps."),theme));
    let backdrop=options("media-material",&p,s.backdrop,labels([
        (BackdropPref::Mica,"Mica"),(BackdropPref::MicaAlt,"Mica Alt"),(BackdropPref::Acrylic,"Acrylic"),(BackdropPref::Solid,"Solid"),(BackdropPref::Glass,"HyperGlass")]),
        |s,v|{s.backdrop=v;if v==BackdropPref::Solid{s.solid_cleartype=true;}},cx);
    panel=panel.child(card(&p,L::Layers,"Window material",Some("Black (OLED) always uses an opaque background."),backdrop));
    let menu=options("media-menu-material",&p,s.menu_material,labels([
        (MenuMaterial::Automatic,"Automatic"),(MenuMaterial::Mica,"Mica"),(MenuMaterial::MicaAlt,"Mica Alt"),(MenuMaterial::Solid,"Solid"),(MenuMaterial::Acrylic,"Acrylic"),(MenuMaterial::Glass,"HyperGlass")]),
        |s,v|s.menu_material=v,cx);
    panel=panel.child(card(&p,L::Layers,"Popup menu material",None,menu));
    let mut accents:Vec<(String,String)>=vec![(String::new(),"Windows accent".into())];
    accents.extend(["#005FB8","#29F7FF","#B35BE8","#C42B1C","#EBAA26","#0F8C55","#FFFFFF"].into_iter().map(|v|(v.into(),v.into())));
    if !accents.iter().any(|(v,_)|v==&s.accent_color){accents.push((s.accent_color.clone(),s.accent_color.clone()));}
    let accent=options("media-accent",&p,s.accent_color.clone(),accents,|s,v|s.accent_color=v,cx);
    panel=panel.child(card(&p,L::SunMoon,"Accent color",None,accent));
    let mut fonts=labels([
        (None,"System"),(Some("Segoe UI".into()),"Segoe UI"),(Some("Segoe UI Variable Text".into()),"Segoe UI Variable"),(Some("Arial".into()),"Arial"),(Some("Consolas".into()),"Consolas")]);
    if let Some(font)=s.font.as_ref().filter(|font|!fonts.iter().any(|(v,_)|v.as_ref()==Some(*font))){fonts.push((Some(font.clone()),font.clone()));}
    let font=options("media-font",&p,s.font.clone(),fonts,|s,v|s.font=v,cx);
    panel=panel.child(card(&p,L::Settings,"Interface font",None,font));
    let size=options("media-text-percent",&p,s.text_percent,[87u16,93,100,112,125].into_iter().map(|n|(n,format!("{n}%"))).collect(),|s,v|s.text_percent=v,cx);
    panel=panel.child(card(&p,L::Settings,"Text size",None,size));
    let motion=options("media-motion",&p,s.animations,labels([(AnimPref::System,"System"),(AnimPref::On,"On"),(AnimPref::Off,"Off")]),|s,v|s.animations=v,cx);
    panel=panel.child(card(&p,L::Activity,"Interface animations",None,motion));
    let season=options("media-season",&p,s.seasonal_decor,labels([(false,"Off"),(true,"On")]),|s,v|s.seasonal_decor=v,cx);
    panel=panel.child(card(&p,L::SunMoon,"Seasonal search decoration",None,season));
    let mut theme_folders:Vec<(String,String)>=vec![(String::new(),"Built-in".into())];
    theme_folders.extend(crate::themes::list().into_iter().map(|s|(s.clone(),s)));
    if !theme_folders.iter().any(|(v,_)|v==&s.theme_folder){theme_folders.push((s.theme_folder.clone(),s.theme_folder.clone()));}
    let folder=options("media-theme-folder",&p,s.theme_folder.clone(),theme_folders,|s,v|s.theme_folder=v,cx);
    panel=panel.child(card(&p,L::Folder,"Custom theme folder",Some("Theme files belong in your HyperMedia profile."),folder));
    if s.backdrop==BackdropPref::Glass&&s.theme!=ThemePref::Black{
        panel=panel.child(section(&p,"HyperGlass"));
        for (id,title,current,set) in [
            ("media-glass-frost","Frost",s.hg_frost,(|s:&mut Settings,v|s.hg_frost=v)as fn(&mut Settings,u8)),
            ("media-glass-tint","Tint",s.hg_tint,|s,v|s.hg_tint=v),
            ("media-glass-refract","Refraction",s.hg_refraction,|s,v|s.hg_refraction=v),
            ("media-glass-saturation","Saturation",s.hg_saturation,|s,v|s.hg_saturation=v),
            ("media-glass-surface","Surface",s.hg_surface,|s,v|s.hg_surface=v),
        ]{
            let mut values:Vec<_>=[0u8,25,50,75,100].into_iter().map(|n|(n,format!("{n}%"))).collect();
            if !values.iter().any(|(n,_)|*n==current){values.push((current,format!("{current}%")));}
            panel=panel.child(card(&p,L::Settings,title,None,options(id,&p,current,values,set,cx)));
        }
    }
    let reset=Button::new("media-theme-reset").small().ghost().label("Reset theme").on_click(cx.listener(|app,_,_,cx|{
        app.appearance.edit_own(|s|{
            let d=Settings::default();s.theme=d.theme;s.backdrop=d.backdrop;s.menu_material=d.menu_material;
            s.accent_color=d.accent_color;s.font=d.font;s.text_percent=d.text_percent;s.animations=d.animations;
            s.seasonal_decor=d.seasonal_decor;s.theme_folder=d.theme_folder;s.solid_cleartype=d.solid_cleartype;
            s.reset_hyperglass();
        },cx);
    })).into_any_element();
    panel.child(card(&p,L::Settings,"Reset appearance",Some("Only changes appearance preferences, not library or playback settings."),reset))
 }
}
