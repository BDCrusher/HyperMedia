
use super::*;
use gpui_kit::component::{ActiveTheme, TitleBar};
use std::cell::RefCell;

const TITLE: &str = "DirectLook Photo Projector";

type Picture = (PathBuf, Arc<RenderImage>);
type SharedPicture = Rc<RefCell<Picture>>;

pub(super) struct Projection {
    handle: WindowHandle<Projector>,
    picture: SharedPicture,
}

impl Projection {
    pub(super) fn sync(&mut self,path:&Path,image:&Arc<RenderImage>,cx:&mut Context<MediaApp>) {
        {
            let mut current=self.picture.borrow_mut();
            if current.0==path && Arc::ptr_eq(&current.1,image) {return;}
            *current=(path.to_owned(),image.clone());
        }
        let handle=self.handle;
        cx.defer(move |cx|{let _=handle.update(cx,|_,_,cx|cx.notify());});
    }
}

pub(super) struct Projector {
    source: WeakEntity<MediaApp>,
    focus: FocusHandle,
    _owner_release: Subscription,
    applied: Option<(WindowBackgroundAppearance,bool)>,
    picture: SharedPicture,
}

impl Projector {
    fn new(source: &Entity<MediaApp>, picture: SharedPicture, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title(TITLE);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            source: source.downgrade(),
            focus,
            _owner_release: cx.observe_release(source, |_, _,cx|cx.notify()),
            applied: None,
            picture,
        }
    }
}

impl Render for Projector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The main viewer publishes a snapshot. Opening another window can
        // render it synchronously; never lease MediaApp back during painting.
        let (path,image)=self.picture.borrow().clone();
        if self.source.upgrade().is_none() {
            window.defer(cx, |window, _| window.remove_window());
        }

        let fullscreen = window.is_fullscreen();
        let settings = cx.global::<crate::settings::Settings>();
        let material = if fullscreen { WindowBackgroundAppearance::Opaque }
            else { super::super::appearance::window_material(settings) };
        let mut p = Palette::for_window(window);
        if !fullscreen && material == WindowBackgroundAppearance::Opaque
            && settings.theme != crate::settings::ThemePref::Black
        { p = p.matte(); }
        if self.applied != Some((material,p.dark)) {
            window.set_background_appearance(material);
            let hwnd = crate::look::window::hwnd_of(window);
            rf_win::window::set_dark_mode(hwnd, p.dark);
            rf_win::window::set_system_corners(hwnd);
            self.applied = Some((material,p.dark));
        }

        v_flex()
            .id("directlook-photo-projector")
            .size_full()
            .track_focus(&self.focus)
            .bg(if fullscreen { black() } else { p.window_bg })
            .text_color(p.text)
            .font_family(cx.theme().font_family.clone())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.is_held || event.keystroke.modifiers.modified() { return; }
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "f11" => window.toggle_fullscreen(),
                    "left" | "right" => { let _=this.source.update(cx, |host,cx| {
                        host.step_photo(event.keystroke.key=="right",cx);
                    }); },
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(!fullscreen, |body| {
                body.child(TitleBar::new().h(crate::theme::titlebar_h()).bg(p.titlebar_bg).border_color(p.border).child(
                    h_flex().w_full().items_center().px_2().gap_2()
                        .child(div().flex_1().text_sm().child(TITLE))
                        .child(Button::new("photo-projector-fullscreen").small().label("Fullscreen")
                            .on_click(|_,window,_|window.toggle_fullscreen()))
                ))
            })
            .child(div()
                .id("photo-projector-picture")
                .w_full().flex_1().min_h_0().overflow_hidden()
                .bg(if fullscreen { black() } else { p.content_bg })
                .on_mouse_down(MouseButton::Left, cx.listener(|_,event:&MouseDownEvent,window,_|{
                    if event.click_count==2 {window.toggle_fullscreen();}
                }))
                .role(Role::Image)
                .aria_label(format!("Projected image: {}",crate::look::viewers::file_name(&path)))
                .child(img(image).size_full().object_fit(ObjectFit::Contain)))
    }
}

impl MediaApp {
    pub(in crate::look::media) fn photo_projector_open(&self) -> bool {
        self.photo_view.projector.is_some()
    }

    pub(in crate::look::media) fn close_photo_projector(&mut self, cx: &mut Context<Self>) {
        if let Some(handle)=self.photo_view.projector.take() {
            let _=handle.handle.update(cx, |_,window,_|window.remove_window());
        }
    }

    pub(super) fn toggle_photo_projector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo_view.projector.is_some() {
            self.close_photo_projector(cx);
            return;
        }
        let Some((path,Photo::Ready(image)))=&self.photo else{return;};
        let (path,image)=(path.clone(),image.clone());
        let picture=Rc::new(RefCell::new((path,self.photo_view.presentation(&image,cx))));
        let for_window=picture.clone();

        let current=window.display(cx);
        let current_id=current.as_ref().map(|display|display.id());
        let display=cx.displays().into_iter().find(|display| Some(display.id())!=current_id)
            .or(current).or_else(||cx.primary_display());
        let opts=WindowOptions {
            display_id:display.as_ref().map(|display|display.id()),
            window_bounds:Some(WindowBounds::Windowed(Bounds::centered(
                display.as_ref().map(|display|display.id()),
                display.as_ref().map(|display|{
                    let bounds=display.visible_bounds();
                    size((bounds.size.width*0.72).clamp(px(460.),px(1200.)),
                        (bounds.size.height*0.72).clamp(px(340.),px(850.)))
                }).unwrap_or(size(px(800.),px(600.))),cx))),
            window_min_size:Some(size(px(300.),px(220.))),
            focus:false,
            ..TitleBar::window_options()
        };
        let host=cx.entity();
        let weak=host.downgrade();
        match cx.open_window(opts, move |window,cx| {
            let id=window.window_handle().window_id();
            cx.new(|cx|{
                let view=Projector::new(&host,for_window,window,cx);
                cx.on_release(move |_,cx|{
                    cx.defer(move |cx|{
                        let _=weak.update(cx, |app,cx|{
                            if app.photo_view.projector.as_ref().is_some_and(|projector|projector.handle.window_id()==id){
                                app.photo_view.projector=None;
                                cx.notify();
                            }
                        });
                    });
                }).detach();
                view
            })
        }) {
            Ok(handle)=>self.photo_view.projector=Some(Projection {handle,picture}),
            Err(error)=>self.message=Some(format!("Could not open projector: {error}").into()),
        }
        cx.notify();
    }
}
