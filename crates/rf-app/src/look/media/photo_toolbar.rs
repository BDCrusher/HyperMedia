use super::*;

pub(super) const BUTTON_WIDTH: f32 = 34.;
pub(super) const BUTTON_HEIGHT: f32 = 32.;
pub(super) const BUTTON_GAP: f32 = 4.;
pub(super) const TOP_HEIGHT: f32 = 42.;
pub(super) const TOP_PADDING: f32 = 4.;
pub(super) const TOP_GAP: f32 = 8.;
const TITLE_MIN: f32 = 136.;

pub(super) fn button_row_width(count: usize) -> f32 {
    count as f32 * BUTTON_WIDTH + count.saturating_sub(1) as f32 * BUTTON_GAP
}

/// Title flexes; right actions never shrink. Only complete custom slots fit.
pub(super) fn visible_tools(width: f32, right_count: usize) -> usize {
    let remaining = width - 2. * (TOP_PADDING + TOP_GAP) - TITLE_MIN
        - button_row_width(right_count);
    ((remaining + BUTTON_GAP) / (BUTTON_WIDTH + BUTTON_GAP)).floor().max(0.) as usize
}

macro_rules! commands {
    ($( $id:ident : ($name:literal, $label:literal, $glyph:ident, $action:expr) ),+ $(,)?) => {
        #[derive(Clone,Copy,PartialEq,Eq, serde::Serialize, serde::Deserialize)]
        pub(super) enum Entry { $($id),+ }
        impl Entry {
            const ALL: &'static [Entry] = &[$(Entry::$id),+];
            fn parts(self) -> (&'static str,&'static str,L,PhotoAction) {
                match self { $(Entry::$id => ($name, $label,L::$glyph,$action)),+ }
            }
        }
    }
}
commands! {
    Previous: ("photo-previous","Previous image",ArrowLeft,PhotoAction::Previous),
    Next: ("photo-next","Next image",ArrowRight,PhotoAction::Next),
    RotateLeft: ("photo-rotate-left","Rotate left (preview only)",RotateCcw,PhotoAction::RotateLeft),
    RotateRight: ("photo-rotate-right","Rotate right (preview only)",RotateCw,PhotoAction::RotateRight),
    FlipH: ("photo-flip-horizontal","Flip horizontally (preview only)",ArrowLeftRight,PhotoAction::FlipH),
    FlipV: ("photo-flip-vertical","Flip vertically (preview only)",ArrowUpDown,PhotoAction::FlipV),
    Crop: ("photo-crop","Crop tool",Crop,PhotoAction::Crop),
    Color: ("photo-color","Color picker",Crosshair,PhotoAction::Color),
    Reload: ("photo-reload","Reload image",RefreshCw,PhotoAction::Reload),
    Gallery: ("photo-filmstrip-toggle","Toggle gallery",Images,PhotoAction::Gallery),
    Checkerboard: ("photo-checkerboard","Checkerboard",LayoutGrid,PhotoAction::Checkerboard),
    Fullscreen: ("photo-focus","Fullscreen",Maximize,PhotoAction::Fullscreen),
    Slideshow: ("photo-slideshow","Slideshow",Monitor,PhotoAction::Slideshow),
    Recycle: ("photo-delete","Recycle image",Trash,PhotoAction::Recycle),
    First: ("photo-first","First image",SkipBack,PhotoAction::First),
    Last: ("photo-last","Last image",SkipForward,PhotoAction::Last),
    ZoomIn: ("photo-zoom-in","Zoom in",ZoomIn,PhotoAction::ZoomIn),
    ZoomOut: ("photo-zoom-out","Zoom out",ZoomOut,PhotoAction::ZoomOut),
    Actual: ("photo-actual","Actual pixels",Square,PhotoAction::Scale(PhotoScale::Actual)),
    Fit: ("photo-fit","Fit to view",Maximize2,PhotoAction::Scale(PhotoScale::Fit)),
    FitWindow: ("photo-window-fit","Fit window to image / restore",PanelTop,PhotoAction::WindowFit),
    SaveCopy: ("photo-save-copy-button","Save PNG copy",Save,PhotoAction::SaveCopy),
    SaveOriginal: ("photo-save-original-button","Save edits to original",FileCheck,PhotoAction::SaveOriginal),
    Export: ("photo-frames-button","Export animation frames",Download,PhotoAction::ExportFrames),
    Edit: ("photo-editor-button","Edit in Windows image editor",Pencil,PhotoAction::Edit),
    Print: ("photo-print-button","Print original",Printer,PhotoAction::Print),
}

const DEFAULT: &[Entry]=&[
    Entry::Previous,Entry::Next,Entry::RotateLeft,Entry::RotateRight,
    Entry::FlipH,Entry::FlipV,Entry::Crop,Entry::Color,Entry::Reload,
    Entry::Gallery,Entry::Checkerboard,Entry::Slideshow,Entry::Recycle,
];

fn preferences_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|p|p.join("directlook-photo-toolbar.json"))
}

pub(super) struct PhotoToolbar {
    order: Vec<Entry>,
    pub(super) editor_open: bool,
}

impl Default for PhotoToolbar {
    fn default() -> Self {
        let saved=preferences_path().and_then(|path| std::fs::read(path).ok())
            .filter(|bytes|bytes.len()<16*1024)
            .and_then(|bytes|serde_json::from_slice::<Vec<Entry>>(&bytes).ok());
        let mut order=Vec::new();
        for entry in saved.as_deref().unwrap_or(DEFAULT) {
            // Older configurations stored Fullscreen among editable commands.
            // It now always lives in the pinned right cluster.
            if *entry != Entry::Fullscreen && !order.contains(entry) {order.push(*entry);}
        }
        Self {order,editor_open:false}
    }
}

impl PhotoToolbar {
    fn save(&self) -> anyhow::Result<()> {
        let Some(path)=preferences_path() else { anyhow::bail!("Settings directory not available"); };
        if let Some(parent)=path.parent(){std::fs::create_dir_all(parent)?;}
        let stage=path.with_extension(format!("{}.tmp",std::process::id()));
        std::fs::write(&stage,serde_json::to_vec_pretty(&self.order)?)?;
        std::fs::rename(&stage,&path)?;
        Ok(())
    }
}

impl MediaApp {
    pub(super) fn photo_controls(&self, limit:usize, position:(usize,usize), strip:bool, ready:bool, local:bool, p:Palette,cx:&Context<Self>) -> AnyElement {
        let (i,count)=position;
        let t=&self.photo_view.tools;
        let kids=t.toolbar.order.iter().filter(|entry| **entry != Entry::Fullscreen).take(limit).map(|entry| {
            let (id,label,glyph,action)=entry.parts();
            let (active,enabled)=match entry {
                Entry::Previous=>(false,i>0),Entry::Next=>(false,i+1<count),
                Entry::First=>(false,i>0),Entry::Last=>(false,i+1<count),
                Entry::Crop=>(t.mode==PhotoTool::Crop,ready),
                Entry::Color=>(t.mode==PhotoTool::Color,ready),
                Entry::Gallery=>(strip,count>1),
                Entry::Checkerboard=>(t.checkerboard,ready),

                Entry::Slideshow=>(t.slideshow.is_some(),count>1),
                Entry::Recycle|Entry::Edit|Entry::Print=>(false,local),
                Entry::SaveOriginal=>(false,self.can_save_photo_original()),
                Entry::Export=>(false,self.photo_view.frames>1 && !t.busy),
                Entry::SaveCopy=>(false,ready && !t.busy),
                _=>(false,ready),
            };
            photo_button(id,glyph,label,self,p,cx).disabled(!enabled).selected(active)
                .on_click(cx.listener(move |this,_,window,cx| this.photo_action(action,window,cx)))
        });
        h_flex().flex_shrink_0().gap(px(BUTTON_GAP)).items_center().children(kids).into_any_element()
    }

    pub(super) fn photo_toolbar_editor(&self,p:Palette,cx:&Context<Self>)->Option<AnyElement>{
        let toolbar=&self.photo_view.tools.toolbar;
        if !toolbar.editor_open {return None;}
        let mut available=toolbar.order.clone();
        available.extend(Entry::ALL.iter().copied().filter(|entry| *entry != Entry::Fullscreen && !toolbar.order.contains(entry)));
        let rows=available.into_iter().enumerate().map(|(id,entry)|{
            let (_,label,glyph,_)=entry.parts();
            let pos=toolbar.order.iter().position(|k|*k==entry);
            h_flex().gap_2().items_center().px_2().py_1()
                .child(photo_toolbar_symbol(glyph))
                .child(div().min_w_0().flex_1().truncate().text_sm().child(label))
                .child(press_button(("photo-toolbar-show",id),self,cx).small()
                    .label(if pos.is_some(){"Hide"}else{"Show"})
                    .accessibility_label(format!("{} {label}",if pos.is_some(){"Hide"}else{"Show"}))
                    .on_click(cx.listener(move |this,_,_,cx|{
                        this.mutate_photo_toolbar(|order|{
                            if let Some(i)=order.iter().position(|k|*k==entry){order.remove(i);}
                            else {order.push(entry);}
                        },cx);
                    })))
                .child(press_button(("photo-toolbar-up",id),self,cx).small().label("Up")
                    .accessibility_label(format!("Move {label} up")).disabled(!pos.is_some_and(|i|i>0))
                    .on_click(cx.listener(move |this,_,_,cx|this.shift_photo_button(entry,false,cx))))
                .child(press_button(("photo-toolbar-down",id),self,cx).small().label("Down")
                    .accessibility_label(format!("Move {label} down")).disabled(!pos.is_some_and(|i|i+1<toolbar.order.len()))
                    .on_click(cx.listener(move |this,_,_,cx|this.shift_photo_button(entry,true,cx))))
        });
        Some(v_flex().w_full().flex_shrink_0().bg(if super::super::reference_style() { p.toolbar_bg } else { p.bar_bg }).px_2().gap_1()
            .child(h_flex().gap_2().items_center().py_1()
                .child(div().min_w_0().flex_1().truncate().text_sm().child("Customize image toolbar"))
                .child(press_button("photo-toolbar-reset",self,cx).small().label("Reset to default")
                    .on_click(cx.listener(|this,_,_,cx|this.mutate_photo_toolbar(|order|*order=DEFAULT.to_vec(),cx))))
                .child(press_button("photo-toolbar-editor-close",self,cx).small().label("Done")
                    .on_click(cx.listener(|this,_,_,cx|{this.photo_view.tools.toolbar.editor_open=false;cx.notify();}))))
            .child(div().id("photo-toolbar-editor-list").max_h(px(230.)).overflow_y_scroll().children(rows))
            .into_any_element())
    }

    fn mutate_photo_toolbar(&mut self, change:impl FnOnce(&mut Vec<Entry>), cx:&mut Context<Self>){
        let toolbar=&mut self.photo_view.tools.toolbar;
        let before=toolbar.order.clone();
        change(&mut toolbar.order);
        if let Err(e)=toolbar.save(){
            toolbar.order=before;
            self.message=Some(format!("Could not save the toolbar: {e}").into());
        }
        cx.notify();
    }

    fn shift_photo_button(&mut self, entry:Entry, down:bool,cx:&mut Context<Self>){
        self.mutate_photo_toolbar(|order|{
            if let Some(index)=order.iter().position(|k|*k==entry){
                let other=if down {(index+1).min(order.len()-1)}else{index.saturating_sub(1)};
                order.swap(index,other);
            }
        },cx);
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn width_budget_never_overlaps_title_or_pinned_buttons() {
        for width in [320., 430., 570., 641., 700., 1024., 1280., 1920.] {
            for right in 4..=5 {
                let slots = visible_tools(width, right);
                let laid_out = 2. * (TOP_PADDING + TOP_GAP) + TITLE_MIN
                    + button_row_width(right) + button_row_width(slots);
                assert!(slots == 0 || laid_out <= width);
                let next = laid_out - button_row_width(slots) + button_row_width(slots + 1);
                assert!(next > width);
            }
        }
        assert_eq!(visible_tools(160., 5), 0);
        assert!(visible_tools(570., 5) >= 5);
        assert!(visible_tools(570., 4) >= visible_tools(570., 5));
    }
}