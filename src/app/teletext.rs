//! Teletext on a page of its own, over the picture.
//!
//! Pages are read from the receiver's mirror stream and decoded here. Collecting starts with the channel, as a
//! page only arrives when the broadcast cycles round to it; a channel's pages are cached in a file for next time.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alptra_engine::daemon::loopback;
use alptra_player::teletext::{TeletextPage, TeletextReader};
use futures::StreamExt;
use gpui::{div, img, prelude::*, px, AnyElement, Context, FontWeight, KeyDownEvent, ObjectFit, RenderImage, Window};

use super::manager::{Dialog, Field, Purpose};
use super::rows::Row;
use super::tv::Severity;
use super::glass;
use super::ui::{self, bar_button, floating_glass, icon, tip};
use super::AlptraApp;
use crate::i18n::t;
use crate::theme::Palette;

/// The receiver's stream port plus one: the copy of the stream other readers than the player take.
const MIRROR_PORT: u16 = 5561;
const FIRST_PAGE: i32 = 100;
/// Height kept under the page for the bar: its 12 from the bottom, its 44, and 12 between it and the page,
/// with the page's own 8 at the top.
const BAR_ROOM: f32 = 8. + 12. + 44. + 12.;
const LAST_PAGE: i32 = 899;
/// Pages kept from a visit are used for this long.
const KEEP_FOR: Duration = Duration::from_secs(6 * 3600);
/// The channels whose pages are kept, most recent first.
const KEPT_CHANNELS: usize = 12;

pub struct Teletext {
    pub open: bool,
    pub page: i32,
    entry: String,
    reader: Option<Arc<TeletextReader>>,
    tap: Option<loopback::Subscription>,
    path: Option<PathBuf>,
    /// Which reader a page or a failure came from.
    serial: u64,
    image: Option<Arc<RenderImage>>,
    /// The page on screen as it came: its width, its height and its BGRA pixels, for saving and copying.
    pixels: Option<(u32, u32, Vec<u8>)>,
    /// The teletext pid the carrier announced for the channel on screen.
    pub live_pid: u16,
}

impl Default for Teletext {
    fn default() -> Self {
        Self {
            open: false,
            page: FIRST_PAGE,
            entry: String::new(),
            reader: None,
            tap: None,
            path: None,
            serial: 0,
            image: None,
            pixels: None,
            live_pid: 0,
        }
    }
}

enum News {
    Page(TeletextPage),
    Failed(String),
}

pub fn is_pid(pid: u16) -> bool {
    pid > 0 && pid < 0x1FFF
}

fn folder() -> PathBuf {
    alptra_engine::data_folder::root().join("teletext")
}

fn path_of(row: &Row) -> Option<PathBuf> {
    let channel = row.satellite.as_ref()?;
    Some(folder().join(format!("{}-{}.pages", channel.satellite_id, row.service_id())))
}

/// The pages of channels not watched for longest go.
fn prune_pages() {
    let Ok(entries) = std::fs::read_dir(folder()) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "pages"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in files.into_iter().skip(KEPT_CHANNELS) {
        if let Err(e) = std::fs::remove_file(&old) {
            log::info!("teletext: old pages not cleared: {e}");
        }
    }
}

/// What the page box says: the number being typed, or the page and whether it is still on its way.
pub fn page_label(entry: &str, page: i32, waiting: bool) -> String {
    if !entry.is_empty() {
        format!("{entry:_<3}")
    } else if waiting {
        format!("{page} …")
    } else {
        page.to_string()
    }
}

/// A digit typed on the teletext page: the entry so far, and the page it completes.
pub fn type_digit(entry: &str, digit: u32) -> (String, Option<i32>) {
    // A page is three figures; the first cannot be nought.
    if entry.is_empty() && digit == 0 {
        return (String::new(), None);
    }
    let typed = format!("{entry}{digit}");
    if typed.len() >= 3 {
        (String::new(), typed.parse().ok())
    } else {
        (typed, None)
    }
}

impl AlptraApp {
    /// The teletext pid the carrier announced, or the stored one; none over the internet.
    fn teletext_pid(&self) -> u16 {
        if self.tv.current_is_iptv() {
            return 0;
        }
        if self.teletext.live_pid != 0 {
            return self.teletext.live_pid;
        }
        self.tv.current.as_ref().and_then(|r| r.satellite.as_ref()).map_or(0, |c| c.teletext_pid)
    }

    /// Starts collecting when the channel on screen carries teletext and the receiver is this window's.
    pub(super) fn update_teletext_reader(&mut self, cx: &mut Context<Self>) {
        let pid = self.teletext_pid();
        let wanted = self.tv.daemon.is_some() && self.tv.current.is_some() && is_pid(pid);
        if !wanted {
            if self.teletext.reader.is_none() {
                return;
            }
            self.stop_teletext_reader();
            if self.teletext.open {
                self.close_teletext(cx);
            }
            return;
        }
        if self.teletext.reader.is_some() {
            return;
        }
        self.teletext.serial += 1;
        let serial = self.teletext.serial;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<News>();
        let failed = tx.clone();
        let reader = Arc::new(TeletextReader::new(
            pid,
            move |page| {
                let _ = tx.unbounded_send(News::Page(page));
            },
            move |why| {
                let _ = failed.unbounded_send(News::Failed(why));
            },
        ));
        cx.spawn(async move |this, cx| {
            while let Some(news) = rx.next().await {
                if this.update(cx, |app, cx| app.teletext_news(serial, news, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();

        let feeding = reader.clone();
        match loopback::subscribe(MIRROR_PORT, move |datagram| feeding.feed(datagram)) {
            Ok(tap) => self.teletext.tap = Some(tap),
            Err(e) => {
                self.teletext_news(serial, News::Failed(e.to_string()), cx);
                return;
            }
        }
        // This channel's pages from last time, read away from the window; the first page asked for then, so
        // it is waiting when teletext is opened.
        let path = self.tv.current.as_ref().and_then(path_of);
        if let Some(path) = path.clone() {
            let keeping = reader.clone();
            crate::app::tv::detach("worker", move || {
                keeping.keep(&path, KEEP_FOR);
                keeping.request(FIRST_PAGE);
            });
        } else {
            reader.request(FIRST_PAGE);
        }
        self.teletext.path = path;
        self.teletext.reader = Some(reader);
        log::info!("teletext: collecting from pid {pid}");
    }

    /// Writes what was collected, then lets the reader go; off the window, it is a few megabytes.
    pub(super) fn stop_teletext_reader(&mut self) {
        let tap = self.teletext.tap.take();
        let Some(reader) = self.teletext.reader.take() else { return };
        let path = self.teletext.path.take();
        crate::app::tv::detach("worker", move || {
            drop(tap);
            if let Some(path) = path {
                reader.save(&path);
            }
            drop(reader);
            prune_pages();
        });
    }

    /// The reader handed over as the program ends, to write what it collected.
    pub(super) fn teletext_quit_job(&mut self) -> impl FnOnce() + Send + 'static {
        let tap = self.teletext.tap.take();
        let reader = self.teletext.reader.take();
        let path = self.teletext.path.take();
        move || {
            drop(tap);
            if let (Some(reader), Some(path)) = (reader, path) {
                reader.save(&path);
            }
        }
    }

    /// Another channel: its pages are its own, and teletext starts again from the first page.
    pub(super) fn teletext_channel_left(&mut self, cx: &mut Context<Self>) {
        self.close_teletext(cx);
        self.stop_teletext_reader();
        self.teletext.live_pid = 0;
        self.teletext.page = FIRST_PAGE;
    }

    fn teletext_news(&mut self, serial: u64, news: News, cx: &mut Context<Self>) {
        if serial != self.teletext.serial {
            return;
        }
        match news {
            News::Page(page) => self.show_teletext_picture(page, cx),
            News::Failed(why) => {
                log::info!("teletext: {why}");
                if self.teletext.open {
                    self.notify_user(t("Teletext could not be read").into(), Severity::Warning, false, cx);
                    self.close_teletext(cx);
                }
            }
        }
    }

    pub(super) fn toggle_teletext(&mut self, cx: &mut Context<Self>) {
        if self.teletext.open {
            self.close_teletext(cx);
            return;
        }
        self.update_teletext_reader(cx);
        if self.teletext.reader.is_none() {
            let why = if is_pid(self.teletext_pid()) {
                t("Teletext could not be read")
            } else {
                t("This channel carries no teletext")
            };
            self.notify_user(why.into(), Severity::Informational, false, cx);
            return;
        }
        self.teletext.open = true;
        self.teletext.entry.clear();
        self.show_teletext_page(self.teletext.page, cx);
    }

    pub(super) fn show_teletext_page(&mut self, page: i32, cx: &mut Context<Self>) {
        let page = page.clamp(FIRST_PAGE, LAST_PAGE);
        self.teletext.page = page;
        self.teletext.entry.clear();
        let Some(reader) = self.teletext.reader.clone() else { return };
        // Nothing to show until it arrives, unless it is here already.
        let had = reader.has(page);
        if !had {
            self.release_teletext_image(cx);
        }
        reader.request(page);
        // The pages either side, so stepping through them does not wait.
        if page > FIRST_PAGE {
            reader.request(page - 1);
        }
        if page < LAST_PAGE {
            reader.request(page + 1);
        }
        log::info!("teletext: page {page}{}", if had { " (had it)" } else { " (waiting)" });
        cx.notify();
    }

    fn show_teletext_picture(&mut self, page: TeletextPage, cx: &mut Context<Self>) {
        if !self.teletext.open || page.number != self.teletext.page {
            return;
        }
        let pixels = (page.width, page.height, page.bgra.clone());
        let (width, height, bgra) = if super::copyright::on() {
            let (small, w, h) = super::copyright::obscure(&page.bgra, page.width, page.height, 6, 3.);
            (w, h, small)
        } else {
            (page.width, page.height, page.bgra)
        };
        let Some(buffer) = image::RgbaImage::from_raw(width, height, bgra) else { return };
        if self.teletext.image.is_none() {
            log::info!("teletext: page {} came, {}x{}", page.number, page.width, page.height);
        }
        self.release_teletext_image(cx);
        self.teletext.image = Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])));
        self.teletext.pixels = Some(pixels);
        cx.notify();
    }

    fn release_teletext_image(&mut self, cx: &mut Context<Self>) {
        self.teletext.pixels = None;
        if let Some(image) = self.teletext.image.take() {
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }

    /// The page on screen at twice its size and the 4:3 shape it is shown at.
    fn teletext_picture(&self) -> Option<image::RgbaImage> {
        let (width, height, bgra) = self.teletext.pixels.as_ref()?;
        let mut rgba = bgra.clone();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        let page = image::RgbaImage::from_raw(*width, *height, rgba)?;
        let shown_w = width * 2;
        Some(image::imageops::resize(&page, shown_w, shown_w * 3 / 4, image::imageops::FilterType::CatmullRom))
    }

    fn teletext_png(&self) -> Option<Vec<u8>> {
        png_of(&self.teletext_picture()?)
    }

    /// Asks where to save the page as a picture, named after the channel, the page and the time.
    fn save_teletext_picture(&mut self, cx: &mut Context<Self>) {
        let Some(png) = self.teletext_png() else { return };
        let channel = self.tv.current.as_ref().map(|r| r.name.clone()).unwrap_or_default();
        let name = picture_name(&channel, self.teletext.page, &chrono::Local::now());
        let chosen = cx.prompt_for_new_path(&pictures(), Some(&name));
        cx.spawn(async move |this, cx| {
            let mut path = match chosen.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(e)) => {
                    log::warn!("teletext: save picker failed: {e}");
                    return;
                }
                _ => return,
            };
            if path.extension().is_none() {
                path.set_extension("png");
            }
            let written = std::fs::write(&path, &png);
            let _ = this.update(cx, |app, cx| match written {
                Ok(()) => {
                    let shown = path.display().to_string();
                    app.notify_user(crate::i18n::f("Teletext page saved: {0}", &[&shown]), Severity::Informational, false, cx);
                }
                Err(e) => {
                    log::warn!("teletext: save {}: {e}", path.display());
                    app.notify_user(crate::i18n::f("The page could not be saved: {0}", &[&e.to_string()]), Severity::Error, false, cx);
                }
            });
        })
        .detach();
    }

    /// The page on the clipboard as a picture.
    fn copy_teletext_picture(&mut self, cx: &mut Context<Self>) {
        let Some(picture) = self.teletext_picture() else { return };
        match copy_picture(&picture, cx) {
            Ok(()) => self.notify_user(t("Teletext page copied").into(), Severity::Informational, false, cx),
            Err(e) => {
                log::warn!("teletext: copy: {e}");
                self.notify_user(t("The page could not be copied").into(), Severity::Error, false, cx);
            }
        }
    }

    pub(super) fn close_teletext(&mut self, cx: &mut Context<Self>) {
        if !self.teletext.open {
            return;
        }
        self.teletext.open = false;
        self.teletext.entry.clear();
        self.release_teletext_image(cx);
        // The reader stays: it goes on collecting, so the next visit is quick.
        log::info!("teletext: closed");
        cx.notify();
    }

    /// The number keys make a page, the page keys step one, Escape closes it. True where the key was used.
    pub(super) fn teletext_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if !self.teletext.open {
            return false;
        }
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        if m.control || m.alt {
            return false;
        }
        let key = keystroke.key.as_str();
        if let Some(digit) = key.strip_prefix("numpad").unwrap_or(key).parse::<u32>().ok().filter(|d| *d <= 9) {
            let (entry, page) = type_digit(&self.teletext.entry, digit);
            self.teletext.entry = entry;
            match page {
                Some(page) => self.show_teletext_page(page, cx),
                None => cx.notify(),
            }
            return true;
        }
        match key {
            "pageup" => self.show_teletext_page(self.teletext.page + 1, cx),
            "pagedown" => self.show_teletext_page(self.teletext.page - 1, cx),
            "escape" => self.close_teletext(cx),
            _ => return false,
        }
        true
    }

    /// Asks which page, between the first and the last a broadcast has.
    fn ask_teletext_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut dialog = Dialog::new(t("Teletext page").to_owned(), Purpose::TeletextPage);
        let mut field = Field::new(cx);
        field.text = self.teletext.page.to_string();
        field.selected = true;
        field.digits_only = true;
        dialog.fields.push(field);
        dialog.primary = Some(t("Show").to_owned());
        self.show_dialog(dialog, false, window, cx);
    }

    /// The page dialog answered.
    pub(super) fn teletext_page_chosen(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Ok(page) = text.trim().parse::<i32>() {
            self.show_teletext_page(page, cx);
        }
    }

    /// The page over the picture's place, opaque, held to four by three, with its buttons under it.
    pub(super) fn teletext_overlay(&self, left: f32, top: f32, width: f32, height: f32, palette: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.teletext.open {
            return None;
        }
        let (box_w, box_h) = super::stage::fit_box((width - 16.).max(1.), (height - BAR_ROOM).max(1.), 4. / 3.);
        let waiting = self.teletext.entry.is_empty()
            && !self.teletext.reader.as_ref().is_some_and(|r| r.has(self.teletext.page));
        let label = page_label(&self.teletext.entry, self.teletext.page, waiting);
        let weak = cx.entity().downgrade();
        let over = palette.on_picture();
        let button = |id: &'static str, name: &'static str, tooltip: &str, act: fn(&mut AlptraApp, &mut Context<AlptraApp>)| {
            let weak = weak.clone();
            bar_button(id, name, 16., false, &over).tooltip(tip(tooltip.to_owned(), over)).on_click(move |_, _, cx| {
                let _ = weak.update(cx, act);
            })
        };
        let goto_weak = weak.clone();
        let goto_hover = glass::pane_hover(&over);
        let page = div()
            .absolute()
            .left(px(8. + ((width - 16.) - box_w).max(0.) / 2.))
            .top(px(8. + ((height - BAR_ROOM) - box_h).max(0.) / 2.))
            .w(px(box_w))
            .h(px(box_h))
            .rounded(px(ui::RADIUS_CHIP))
            .overflow_hidden()
            .bg(glass::picture_ground())
            .border_1()
            .border_color(glass::picture_edge())
            .children(self.teletext.image.clone().map(|image| img(image).size_full().object_fit(ObjectFit::Fill)));
        let bar = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(12.))
            .flex()
            .justify_center()
            .child(
                floating_glass()
                    .p(px(5.))
                    .rounded(px(ui::RADIUS_PANEL))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(button("teletext-previous", "chevron-left", t("Previous page"), |app, cx| {
                        app.show_teletext_page(app.teletext.page - 1, cx)
                    }))
                    .child(
                        div()
                            .h(px(30.))
                            .px(px(14.))
                            .min_w(px(70.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(ui::RADIUS_CHIP))
                            .bg(over.well)
                            .border_1()
                            .border_color(glass::lit_edge(&over))
                            .font_family("Consolas")
                            .text_size(px(15.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(if waiting { over.text_secondary } else { over.sky })
                            .child(label),
                    )
                    .child(button("teletext-next", "chevron-right", t("Next page"), |app, cx| {
                        app.show_teletext_page(app.teletext.page + 1, cx)
                    }))
                    .child(ui::vertical_rule(20., &over).mx(px(3.)))
                    .child(
                        div()
                            .id("teletext-goto")
                            .h(px(34.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(ui::RADIUS_CONTROL))
                            .cursor_pointer()
                            .hover(move |s| s.bg(goto_hover))
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(over.text)
                            .on_click(move |_, window, cx| {
                                let _ = goto_weak.update(cx, |app, cx| app.ask_teletext_page(window, cx));
                            })
                            .child(icon("hash", 14.).text_color(over.text_secondary))
                            .child(t("Page…")),
                    )
                    .child(ui::vertical_rule(20., &over).mx(px(3.)))
                    .child(button("teletext-save", "download", t("Save the page as a picture"), |app, cx| app.save_teletext_picture(cx)))
                    .child(button("teletext-copy", "copy", t("Copy the page as a picture"), |app, cx| app.copy_teletext_picture(cx)))
                    .child(button("teletext-close", "x", t("Close"), |app, cx| app.close_teletext(cx))),
            );
        Some(
            div()
                .id("teletext")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .bg(glass::picture_ground())
                .occlude()
                .child(page)
                .child(bar)
                .into_any_element(),
        )
    }
}

/// "Teletext TRT 1 p100 2026-12-12 21-05-33.png": nothing a file name cannot hold.
fn picture_name(channel: &str, page: i32, at: &chrono::DateTime<chrono::Local>) -> String {
    let channel: String = channel.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '-' } else { c }).collect();
    let channel = channel.trim();
    let stamp = at.format("%Y-%m-%d %H-%M-%S");
    if channel.is_empty() {
        format!("{} p{page} {stamp}.png", t("Teletext"))
    } else {
        format!("{} {channel} p{page} {stamp}.png", t("Teletext"))
    }
}

fn png_of(picture: &image::RgbaImage) -> Option<Vec<u8>> {
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// A bitmap as the clipboard's device-independent form: the header, then the rows bottom up in BGRA.
#[cfg_attr(not(windows), allow(dead_code))]
fn dib_of(picture: &image::RgbaImage) -> Vec<u8> {
    let (width, height) = picture.dimensions();
    let mut out = Vec::with_capacity(40 + (width * height * 4) as usize);
    for value in [40u32, width, height] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(width * height * 4).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for row in picture.rows().rev() {
        for pixel in row {
            let [r, g, b, a] = pixel.0;
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    out
}

/// The picture on the clipboard both as a bitmap, which every program takes, and as a PNG.
#[cfg(windows)]
fn copy_picture(picture: &image::RgbaImage, _: &mut gpui::App) -> anyhow::Result<()> {
    use windows::core::w;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_DIB;

    let png = png_of(picture).ok_or_else(|| anyhow::anyhow!("png"))?;
    let dib = dib_of(picture);
    // SAFETY: each block is filled while locked and given to the clipboard, which owns it from then on.
    unsafe {
        let put = |format: u32, data: &[u8]| -> anyhow::Result<()> {
            let global = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
            let target = GlobalLock(global);
            if target.is_null() {
                anyhow::bail!("lock");
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), target.cast::<u8>(), data.len());
            let _ = GlobalUnlock(global);
            SetClipboardData(format, Some(HANDLE(global.0)))?;
            Ok(())
        };
        OpenClipboard(None)?;
        let result = (|| {
            EmptyClipboard()?;
            put(CF_DIB.0 as u32, &dib)?;
            put(RegisterClipboardFormatW(w!("PNG")), &png)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn copy_picture(picture: &image::RgbaImage, cx: &mut gpui::App) -> anyhow::Result<()> {
    let png = png_of(picture).ok_or_else(|| anyhow::anyhow!("png"))?;
    cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, png)));
    Ok(())
}

/// The user's pictures folder; the home folder where it is not known.
#[cfg(windows)]
fn pictures() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is read once and freed with the allocator that made it.
    let found = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok().and_then(|path| {
            let text = path.to_string().ok();
            CoTaskMemFree(Some(path.0 as *const _));
            text
        })
    };
    found.map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)).unwrap_or_default()
}

#[cfg(not(windows))]
fn pictures() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let pictures = home.join("Pictures");
    if pictures.is_dir() {
        pictures
    } else {
        home
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_rows_run_bottom_up_in_bgra() {
        let mut picture = image::RgbaImage::new(1, 2);
        picture.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        picture.put_pixel(0, 1, image::Rgba([4, 5, 6, 255]));
        let dib = dib_of(&picture);
        assert_eq!(dib.len(), 40 + 8);
        assert_eq!(&dib[40..], &[6, 5, 4, 255, 3, 2, 1, 255]);
    }

    #[test]
    fn picture_names_hold_no_forbidden_characters() {
        use chrono::TimeZone;
        let at = chrono::Local.with_ymd_and_hms(2026, 12, 12, 21, 5, 33).unwrap();
        let name = picture_name("A/B: TV", 100, &at);
        assert!(name.ends_with(" A-B- TV p100 2026-12-12 21-05-33.png"), "{name}");
        assert!(picture_name("", 888, &at).ends_with(" p888 2026-12-12 21-05-33.png"));
    }

    #[test]
    fn pages_typed_on_the_keys() {
        assert_eq!(type_digit("", 0), (String::new(), None));
        assert_eq!(type_digit("", 3), ("3".into(), None));
        assert_eq!(type_digit("3", 0), ("30".into(), None));
        assert_eq!(type_digit("30", 2), (String::new(), Some(302)));
    }

    #[test]
    fn page_box_text() {
        assert_eq!(page_label("", 100, false), "100");
        assert_eq!(page_label("", 100, true), "100 …");
        assert_eq!(page_label("3", 100, true), "3__");
        assert_eq!(page_label("31", 100, false), "31_");
        assert!(is_pid(0x20) && !is_pid(0) && !is_pid(0x1FFF));
    }
}
