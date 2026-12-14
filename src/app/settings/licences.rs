//! Third-party licences per project: list on the left; licence, source and full text on the right. Texts come
//! from the licences folder next to the executable; the UI toolkit's licence is embedded.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{div, prelude::*, px, AnyElement, Context, FontWeight, Window};

use super::widgets::{self, DialogButton};
use super::{Dialog, DialogBody, DialogContent, SettingsView};
use crate::i18n::{t, t_owned};
use crate::theme::Palette;

/// Source of a project's text: files in the licences folder, or embedded text.
#[derive(Clone, Copy, Debug)]
enum Texts {
    Files(&'static [&'static str]),
    Embedded(&'static str, &'static str),
    /// Shown when the project ships no licence text: data rather than software.
    Note(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct LicensedPart {
    name: &'static str,
    licence: &'static str,
    source: &'static str,
    texts: Texts,
}

const fn part(name: &'static str, licence: &'static str, source: &'static str, texts: Texts) -> LicensedPart {
    LicensedPart { name, licence, source, texts }
}

/// Third-party components of this build, including the UI toolkit.
const LICENSED_PARTS: &[LicensedPart] = &[
    part(
        "FFmpeg 8.1",
        "LGPL-3.0-or-later",
        "https://github.com/BtbN/FFmpeg-Builds",
        Texts::Files(&["FFmpeg-LGPL-3.0.txt", "GPL-3.0.txt"]),
    ),
    part(
        "yt-dlp",
        "Unlicense",
        "https://github.com/yt-dlp/yt-dlp",
        Texts::Files(&["yt-dlp-Unlicense.txt", "../yt-dlp/_internal/THIRD_PARTY_LICENSES.txt"]),
    ),
    part(
        "usb-dvbs2-daemon",
        "GPL-2.0",
        "https://github.com/xacnio/usb-dvbs2-driver",
        Texts::Files(&["usb-dvbs2-daemon-GPL-2.0.txt"]),
    ),
    part(
        "libdvbcsa",
        "GPL-2.0-or-later",
        "https://code.videolan.org/videolan/libdvbcsa",
        Texts::Files(&["usb-dvbs2-daemon-GPL-2.0.txt"]),
    ),
    part("libusb 1.0.27", "LGPL-2.1-or-later", "https://github.com/libusb/libusb", Texts::Files(&["libusb-LGPL-2.1.txt"])),
    part(
        "libwdi 1.5.1",
        "LGPL-3.0-or-later",
        "https://github.com/pbatard/libwdi",
        Texts::Files(&["libwdi-LGPL-3.0.txt", "libwdi-SOURCE.txt", "GPL-3.0.txt"]),
    ),
    part(
        "tv-logo/tv-logos",
        "CC BY-SA / CC BY-NC-SA",
        "https://github.com/tv-logo/tv-logos",
        Texts::Note(
            "The channel logos come from the tv-logos project by Tapio Sinnertwin, resized; the square versions \
             Discord shows are published at github.com/xacnio/tv-logos-square. The project offers them under \
             Creative Commons ShareAlike licences (CC BY-SA and CC BY-NC-SA). Each logo is the trademark or other \
             intellectual property of its owner and is shown only to identify its channel; Alptra TV is not \
             affiliated with or endorsed by any of them.",
        ),
    ),
    part(
        "iptv-org database",
        "Unlicense",
        "https://github.com/iptv-org/api",
        Texts::Note(
            "The countries and languages of channels in iptv-org playlists are read from the iptv-org database, \
             released into the public domain under the Unlicense.",
        ),
    ),
    part(
        "SQLite",
        "Public domain",
        "https://sqlite.org",
        Texts::Note(
            "SQLite is in the public domain: anyone is free to copy, modify, publish, use, compile, sell or \
             distribute it.",
        ),
    ),
    part(
        "GPUI",
        "Apache-2.0",
        "https://github.com/zed-industries/zed",
        Texts::Embedded("LICENSE-APACHE", include_str!("../../../vendor/gpui/LICENSE-APACHE")),
    ),
    part(
        "Manrope",
        "OFL-1.1",
        "https://github.com/sharanda/manrope",
        Texts::Embedded("Manrope-LICENSE.txt", include_str!("../../../assets/fonts/Manrope-LICENSE.txt")),
    ),
    part("Lucide", "ISC", "https://github.com/lucide-icons/lucide", Texts::Embedded("LICENSE", LUCIDE_LICENCE)),
];

/// The icon set's licence as published by its project.
const LUCIDE_LICENCE: &str = "ISC License

Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of Feather (MIT). All other \
copyright (c) for Lucide are held by Lucide Contributors 2022.

Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby \
granted, provided that the above copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED \"AS IS\" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING \
ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, \
DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, \
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE \
OR PERFORMANCE OF THIS SOFTWARE.

The portions from Feather are under the MIT License:

Copyright (c) 2013-2022 Cole Bemis

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated \
documentation files (the \"Software\"), to deal in the Software without restriction, including without limitation \
the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to \
permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of \
the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO \
THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE \
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, \
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE \
SOFTWARE.
";

/// The project's texts in sequence, each under its name, or its note when it ships none.
fn licence_text(part: &LicensedPart, folder: &Path) -> String {
    let files = match part.texts {
        Texts::Note(note) => return t_owned(note),
        Texts::Embedded(name, text) => return format!("── {name} ──\n\n{}", text.replace("\r\n", "\n")),
        Texts::Files(files) => files,
    };
    let mut text = String::new();
    for file in files {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let name = Path::new(file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        text.push_str(&format!("── {name} ──\n\n"));
        match std::fs::read_to_string(folder.join(file)) {
            Ok(body) => text.push_str(&body.replace("\r\n", "\n")),
            Err(_) => text.push_str(t("The licence file was not found beside the program.")),
        }
    }
    text
}

/// Splits text at paragraph breaks into chunks of a few thousand characters.
fn pieces(text: &str) -> Vec<String> {
    const SIZE: usize = 3000;
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = floor_char(text, (start + SIZE).min(text.len()));
        if end < text.len() {
            if let Some(paragraph) = text[start..end].rfind("\n\n").filter(|&at| at > 0) {
                end = start + paragraph + 2;
            }
        }
        if end <= start {
            end = ceil_char(text, start + 1);
        }
        out.push(text[start..end].trim_end_matches('\n').to_owned());
        start = end;
    }
    out
}

fn floor_char(text: &str, mut at: usize) -> usize {
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn ceil_char(text: &str, mut at: usize) -> usize {
    while at < text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

fn licences_folder() -> PathBuf {
    alptra_engine::daemon::native_location::program_files().join("licenses")
}

impl SettingsView {
    pub(super) fn show_licences(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.choose_licence(0, cx);
        let content: DialogContent = Rc::new(|view: &mut SettingsView, palette: &Palette, _: &mut Window, cx: &mut Context<SettingsView>| {
            view.licences_body(palette, cx)
        });
        self.open_dialog(
            Dialog {
                title: t("Third-party licences").to_owned(),
                body: DialogBody::Custom(content),
                primary: None,
                secondary: None,
                close: Some(t("Close").to_owned()),
                default: DialogButton::Close,
                primary_enabled: true,
                width: 908.,
                answer: Rc::new(|view, _, _, _| view.about.licence_pieces = None),
            },
            cx,
        );
    }

    /// Loads the project's texts off the UI thread.
    fn choose_licence(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(part) = LICENSED_PARTS.get(index).copied() else { return };
        self.about.licence = index;
        self.about.licence_pieces = None;
        self.about.licence_text_scroll = gpui::ScrollHandle::new();
        self.about.licence_serial += 1;
        let serial = self.about.licence_serial;
        self.work(
            cx,
            move || pieces(&licence_text(&part, &licences_folder())),
            move |view, pieces, cx| {
                if view.about.licence_serial == serial {
                    view.about.licence_pieces = Some(pieces);
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn licences_body(&mut self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.about.licence;
        let list_scroll = self.about.licence_list_scroll.clone();
        let text_scroll = self.about.licence_text_scroll.clone();
        let mut list = div()
            .id("licence-parts")
            .flex_1()
            .min_w_0()
            .overflow_y_scroll()
            .track_scroll(&list_scroll)
            .p(px(4.))
            .rounded(px(crate::app::ui::RADIUS_PANEL))
            .bg(crate::app::glass::side_ground(palette))
            .border_1()
            .border_color(crate::app::glass::hairline(palette))
            .flex()
            .flex_col()
            .gap(px(2.));
        for (index, part) in LICENSED_PARTS.iter().enumerate() {
            let selected = index == chosen;
            list = list.child(
                crate::app::ui::list_row(("licence-part", index), selected, palette)
                    .flex_col()
                    .items_start()
                    .px(px(12.))
                    .py(px(6.))
                    .child(div().w_full().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).truncate().child(part.name))
                    .child(div().w_full().text_size(px(12.)).truncate().text_color(palette.text_secondary).child(part.licence))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.about.licence != index {
                            view.choose_licence(index, cx);
                        }
                    })),
            );
        }

        let part = LICENSED_PARTS[chosen.min(LICENSED_PARTS.len() - 1)];
        let source = part.source;
        let mut text = div().id(("licence-text", chosen)).flex_1().min_w_0().overflow_y_scroll().track_scroll(&text_scroll).flex().flex_col();
        match &self.about.licence_pieces {
            Some(pieces) => {
                for piece in pieces {
                    text = text.child(
                        div().pr(px(12.)).pb(px(12.)).font_family("Cascadia Mono").text_size(px(12.)).child(piece.clone()),
                    );
                }
            }
            None => text = text.child(widgets::progress_ring("licence-reading", palette)),
        }
        let detail = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).child(part.name))
            .child(div().text_size(px(12.5)).text_color(palette.text_secondary).child(part.licence))
            .child(widgets::hyperlink("licence-source", source.replace("https://", ""), palette, cx, move |_, _, _| {
                widgets::open_url(source)
            }))
            .child(
                crate::app::ui::scroll_row(text, crate::app::ui::scrollbar("licence-text-bar", &text_scroll, palette))
                    .flex_1()
                    .mt(px(8.)),
            );
        let list = crate::app::ui::scroll_row(list, crate::app::ui::scrollbar("licence-parts-bar", &list_scroll, palette))
            .w(px(240.))
            .flex_none()
            .h_full();

        div().w(px(860.)).h(px(520.)).flex().gap(px(16.)).child(list).child(detail).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licence_pieces_cut_at_paragraphs() {
        let paragraph = "x".repeat(1000);
        let text = [paragraph.as_str(); 5].join("\n\n");
        let cut = pieces(&text);
        assert!(cut.len() >= 2);
        assert!(cut.iter().all(|piece| piece.len() <= 3000 && !piece.ends_with('\n')));
        assert_eq!(cut.concat().replace('\n', "").len(), 5000);
    }

    #[test]
    fn licence_pieces_keep_characters_whole() {
        let text = "ş".repeat(4000);
        assert_eq!(pieces(&text).concat(), text);
    }

    #[test]
    fn licence_text_says_when_a_file_is_missing() {
        let part = LICENSED_PARTS[0];
        let text = licence_text(&part, Path::new("no-such-folder-for-licences"));
        assert!(text.starts_with("── FFmpeg-LGPL-3.0.txt ──"));
        assert!(text.contains("── GPL-3.0.txt ──"));
    }

    #[test]
    fn licence_font_and_icons_are_credited() {
        let font = LICENSED_PARTS.iter().find(|part| part.name == "Manrope").unwrap();
        assert!(licence_text(font, Path::new(".")).contains("SIL OPEN FONT LICENSE"));
        let icons = LICENSED_PARTS.iter().find(|part| part.name == "Lucide").unwrap();
        assert!(licence_text(icons, Path::new(".")).contains("ISC License"));
    }

    #[test]
    fn licence_toolkit_text_is_compiled_in() {
        let gpui = LICENSED_PARTS.iter().find(|part| part.name == "GPUI").unwrap();
        assert!(licence_text(gpui, Path::new(".")).contains("Apache License"));
    }
}
