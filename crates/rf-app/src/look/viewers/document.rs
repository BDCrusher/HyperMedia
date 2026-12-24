//! Documents shown without the program that made them: Word, Excel, PowerPoint and
//! OpenDocument files, RTF and HTML as formatted text; SQLite databases, crash dumps and
//! prefetch files as a summary (`rf_win::docs` turns them into Markdown or HTML). Text and
//! structure only: no fonts, pictures or page layout.
//!
//! The file is read on a background thread; "Opening…" shows until it is ready.

use gpui_kit::*;

use crate::look::viewer::{Prepared, Probe, Viewer};
use crate::t;
use rf_win::docs::{Doc, Kind};

pub(crate) fn open_web_link(url:&SharedString, event:&ClickEvent, _: &mut Window, cx:&mut App) {
    let activate=match event {
        ClickEvent::Mouse(click)=>matches!(click.up.button,MouseButton::Left|MouseButton::Middle),
        ClickEvent::Keyboard(_)=>true,
        ClickEvent::Touch(click)=>!click.long_press,
    };
    if activate && web_link(url.as_ref()) {cx.open_url(url.as_ref());}
}

fn web_link(link:&str)->bool {
    let Some((scheme,tail))=link.split_once("://") else {return false};
    let host=tail.split(['/','?','#']).next().unwrap_or_default();
    (scheme.eq_ignore_ascii_case("https")||scheme.eq_ignore_ascii_case("http"))
        && !host.is_empty() && !host.contains('@')
        && !link.chars().any(|c|c.is_control()||c.is_whitespace()||c=='\\')
}

#[cfg(test)]
mod open_link_tests {
    use super::web_link;

#[test]
fn document_links_send_only_web_addresses_to_the_shell() {
    assert!(web_link("https://example.invalid/page#section"));
    assert!(web_link("HTTP://example.invalid"));
    assert!(!web_link("notes.txt"));
    assert!(!web_link("mailto:team@example.invalid"));
    assert!(!web_link("https:///notes.txt"));
}
}

#[derive(Default)]
pub struct DocumentViewer {
    view: Option<Entity<DocView>>,
}

struct DocView {
    /// None while the file is being read.
    doc: Option<Result<Doc, String>>,
}

impl Render for DocView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::text::TextView;
        let p = crate::theme::Palette::for_window(window);
        let page = div().id("dl-doc-scroll").size_full().overflow_y_scroll().bg(p.content_bg).text_color(p.text).px_8().py_6();
        match &self.doc {
            None => div().size_full().p_6().text_sm().text_color(p.text_secondary).child(t!("Açılıyor…")).into_any_element(),
            Some(Err(e)) => div().size_full().p_4().text_color(p.danger).child(crate::i18n::td(e)).into_any_element(),
            Some(Ok(Doc::Markdown(md))) => page.child(TextView::markdown("dl-doc", SharedString::from(md.clone())).on_link_click(open_web_link)).into_any_element(),
            Some(Ok(Doc::Html(html))) => page.child(TextView::html("dl-doc", SharedString::from(html.clone())).on_link_click(open_web_link)).into_any_element(),
        }
    }
}

fn kind(f: &Probe) -> Option<Kind> {
    if !f.is_file() {
        return None;
    }
    rf_win::docs::kind_of(&f.ext, &f.head)
}

impl Viewer for DocumentViewer {
    fn name(&self) -> &'static str {
        "document"
    }
    fn priority(&self) -> i32 {
        // ahead of the archive viewer (a docx is a zip) and the text viewer (HTML, RTF)
        -4
    }
    fn can_handle(&self, f: &Probe) -> bool {
        kind(f).is_some()
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let (path, kind) = (f.path.clone(), kind(f));
        self.view = Some(cx.new(|cx| {
            if let Some(kind) = kind {
                let task = cx.background_spawn(async move { rf_win::docs::read(&path, kind, &|s| crate::i18n::t(s).to_string()).map_err(|e| format!("{e:#}")) });
                cx.spawn(async move |this, cx| {
                    let doc = task.await;
                    let _ = this.update(cx, |v: &mut DocView, cx| {
                        v.doc = Some(doc);
                        cx.notify();
                    });
                })
                .detach();
            }
            DocView { doc: None }
        }));
        Prepared::new((900.0, 760.0), super::file_name(&f.path))
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        match &self.view {
            Some(v) => v.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}
