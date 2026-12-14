//! Donate page: a button opening the coffee page, and crypto addresses with copy buttons.
//! No server is contacted and nothing is unlocked.

use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui::{div, img, prelude::*, px, AnyElement, ClipboardItem, Context, FontWeight, Image, ImageFormat, Window};

use super::widgets::{self, DialogButton, Severity};
use super::{Dialog, DialogBody, DialogContent, SettingsView};
use crate::app::ui::caution;
use crate::i18n::t;
use crate::theme::Palette;
use crate::app::glass;

/// The page the donate button opens.
pub const COFFEE_URL: &str = "https://buymeacoffee.com/xacnio";

/// One address: coin, network, the address as given, and the URI scheme for its QR code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CryptoAddress {
    pub coin: &'static str,
    pub network: &'static str,
    pub address: &'static str,
    pub scheme: Option<&'static str>,
}

impl CryptoAddress {
    /// What the QR code carries.
    pub fn qr_text(&self) -> String {
        match self.scheme {
            Some(scheme) => format!("{scheme}:{}", self.address),
            None => self.address.to_owned(),
        }
    }
}

const fn address(coin: &'static str, network: &'static str, address: &'static str, scheme: Option<&'static str>) -> CryptoAddress {
    CryptoAddress { coin, network, address, scheme }
}

/// Copied verbatim: 0x addresses are checksummed, so case matters.
pub const CRYPTO_ADDRESSES: &[CryptoAddress] = &[
    address("BTC", "Bitcoin", "bc1q068tezys9ajh48a4kqu49n3j2j0ehufe9j7w7q", Some("bitcoin")),
    address("LTC", "Litecoin", "ltc1q960y9z52ndwc563dj78h9k5lhrwpundnm39cnf", Some("litecoin")),
    address("ETH", "Ethereum", "0x722a2755B766Ec4583f531621D8B3C2915704bBc", Some("ethereum")),
    address("ETC", "Ethereum Classic", "0xe8D35797052b0563905b29A33945ec2aD5a5f51E", None),
    address("TRX", "TRON", "TCfnv3VkoHTcbJ9y7H2So92eyeddkKQQTR", None),
    address("USDT", "TRC20", "TCfnv3VkoHTcbJ9y7H2So92eyeddkKQQTR", None),
    address("USDT", "BEP20", "0x722a2755B766Ec4583f531621D8B3C2915704bBc", None),
    address("USDT", "ERC20", "0x722a2755B766Ec4583f531621D8B3C2915704bBc", None),
    address("TON", "TON", "UQD5h7jhsUeeIMlpEQ9qMpaT0ZMOLvVdXYekChe3hEySwPJk", None),
];

const WRONG_NETWORK: &str = "Send only the coin/network shown to each address. Coins sent on the wrong network are lost.";

/// The coin's icon, embedded.
fn coin_image(coin: &str) -> Option<Arc<Image>> {
    static IMAGES: OnceLock<Vec<(&'static str, Arc<Image>)>> = OnceLock::new();
    let images = IMAGES.get_or_init(|| {
        let png = |bytes: &[u8]| Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec()));
        vec![
            ("BTC", png(include_bytes!("crypto/btc.png"))),
            ("LTC", png(include_bytes!("crypto/ltc.png"))),
            ("ETH", png(include_bytes!("crypto/eth.png"))),
            ("ETC", png(include_bytes!("crypto/etc.png"))),
            ("TRX", png(include_bytes!("crypto/trx.png"))),
            ("USDT", png(include_bytes!("crypto/usdt.png"))),
            ("TON", png(include_bytes!("crypto/ton.png"))),
        ]
    });
    images.iter().find(|(name, _)| *name == coin).map(|(_, image)| image.clone())
}

/// QR code side length on screen.
const QR_SIDE: f32 = 220.;

/// Renders `text` as a QR code with a quiet zone; each module is a pixel block so it stays sharp when scaled down.
fn qr_image(text: &str) -> Option<Arc<Image>> {
    const QUIET: usize = 2;
    const MODULE: usize = 10;
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let side = ((width + QUIET * 2) * MODULE) as u32;
    let picture = image::RgbaImage::from_fn(side, side, |x, y| {
        let (column, row) = (x as usize / MODULE, y as usize / MODULE);
        let dark = (QUIET..QUIET + width).contains(&column)
            && (QUIET..QUIET + width).contains(&row)
            && colors[(row - QUIET) * width + column - QUIET] == qrcode::Color::Dark;
        if dark { image::Rgba([0, 0, 0, 255]) } else { image::Rgba([255, 255, 255, 255]) }
    });
    let mut png = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner())))
}

/// Opens the coffee page in the default browser; only an https URL is ever opened.
fn open_coffee_page() -> bool {
    if !COFFEE_URL.starts_with("https://") {
        return false;
    }
    super::widgets::open_url(COFFEE_URL);
    true
}

impl SettingsView {
    pub(super) fn render_web_donation(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let body = div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(10.))
            .child(widgets::accent_button("donate-coffee", t("Buy me a coffee"), true, palette, cx, |view, _, cx| {
                view.work(cx, open_coffee_page, |view, opened, cx| {
                    view.support.saying = (!opened)
                        .then(|| (t("The page could not be opened in your browser.").to_owned(), Severity::Warning));
                    cx.notify();
                });
            }))
            .child(widgets::line(
                t("The page opens in your browser. Donations are optional and do not unlock features."),
                palette,
            ));
        vec![widgets::group(Some(t("Donate").into()), None, vec![div().py(px(16.)).child(body).into_any_element()], palette)]
    }

    pub(super) fn render_crypto_donation(&mut self, palette: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        const ID: &str = "donate-crypto";
        let mut out = vec![self
            .expander_header(ID, div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(t("Donate with crypto")), palette, cx)
            .into_any_element()];
        if self.expanded.contains(ID) {
            let mut body = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .pt(px(8.))
                .child(widgets::info_bar(Severity::Warning, None, t(WRONG_NETWORK), palette));
            for (index, entry) in CRYPTO_ADDRESSES.iter().enumerate() {
                body = body.child(self.crypto_row(index, *entry, palette, cx));
            }
            out.push(body.into_any_element());
        }
        out
    }

    fn crypto_row(&mut self, index: usize, entry: CryptoAddress, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let copied = self.support.copied == Some(index);
        let coin = div()
            .w(px(110.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(coin_image(entry.coin).map(|image| img(image).w(px(30.)).h(px(30.))))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child(entry.coin))
            .child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .pt(px(1.))
                    .pb(px(2.))
                    .rounded(px(crate::app::ui::RADIUS_BADGE))
                    .bg(palette.layer)
                    .border_1()
                    .border_color(crate::app::glass::hairline(palette))
                    .text_size(px(11.))
                    .text_color(palette.text_secondary)
                    .child(entry.network),
            );
        let actions = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(
                widgets::button(("donate-copy", index), if copied { t("Copied") } else { t("Copy") }, true, palette, cx, move |view, _, cx| {
                    view.copy_address(index, entry, cx)
                })
                .min_w(px(76.)),
            )
            .child(widgets::icon_button(("donate-qr", index), "qr-code", t("QR code"), true, palette, cx, move |view, _, cx| {
                view.show_address_qr(index, entry, cx)
            }));
        div()
            .px(px(18.))
            .py(px(12.))
            .rounded(px(crate::app::ui::RADIUS_PANEL))
            .bg(crate::app::glass::panel_fill(palette))
            .border_1()
            .border_color(crate::app::glass::edge(palette))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(coin)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family("Cascadia Mono")
                    .text_size(px(13.))
                    .child(entry.address),
            )
            .child(actions)
            .into_any_element()
    }

    fn copy_address(&mut self, index: usize, entry: CryptoAddress, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(entry.address.to_owned()));
        self.support.copied = Some(index);
        self.support.copy_serial += 1;
        let serial = self.support.copy_serial;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |view, cx| {
                if view.support.copy_serial == serial {
                    view.support.copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// The code on white (scanners need it), the address below it, and the warning.
    fn show_address_qr(&mut self, index: usize, entry: CryptoAddress, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let code = qr_image(&entry.qr_text());
        let content: DialogContent = Rc::new(move |view: &mut SettingsView, palette: &Palette, _: &mut Window, cx: &mut Context<SettingsView>| {
            let copied = view.support.copied == Some(index);
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .children(code.clone().map(|code| {
                    div().flex().justify_center().child(
                        div()
                            .p(px(10.))
                            .rounded(px(crate::app::ui::RADIUS_CONTROL))
                            .bg(glass::paper())
                            .child(img(code).size(px(QR_SIDE))),
                    )
                }))
                .child(
                    div()
                        .p(px(12.))
                        .rounded(px(crate::app::ui::RADIUS_CONTROL))
                        // A white plate in both themes, so the address reads like print.
                        .bg(glass::paper())
                        .text_color(glass::paper_ink())
                        .font_family("Cascadia Mono")
                        .text_size(px(14.))
                        .flex()
                        .justify_center()
                        .child(entry.address),
                )
                .child(
                    div().flex().justify_center().child(
                        widgets::button(("donate-qr-copy", index), if copied { t("Copied") } else { t("Copy") }, true, palette, cx, move |view, _, cx| {
                            view.copy_address(index, entry, cx)
                        })
                        .min_w(px(76.)),
                    ),
                )
                .child(div().text_size(px(12.)).text_color(caution(palette)).child(t(WRONG_NETWORK)))
                .into_any_element()
        });
        self.open_dialog(
            Dialog {
                title: format!("{} · {}", entry.coin, entry.network),
                body: DialogBody::Custom(content),
                primary: None,
                secondary: None,
                close: Some(t("Close").to_owned()),
                default: DialogButton::Close,
                primary_enabled: true,
                width: 400.,
                answer: Rc::new(|_, _, _, _| {}),
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_address_makes_a_code() {
        for entry in CRYPTO_ADDRESSES {
            assert!(qr_image(&entry.qr_text()).is_some(), "{}", entry.coin);
        }
    }

    #[test]
    fn qr_text_uses_the_scheme_where_given() {
        assert_eq!(CRYPTO_ADDRESSES[0].qr_text(), "bitcoin:bc1q068tezys9ajh48a4kqu49n3j2j0ehufe9j7w7q");
        assert_eq!(CRYPTO_ADDRESSES[3].qr_text(), CRYPTO_ADDRESSES[3].address);
    }

    #[test]
    fn every_coin_has_its_mark() {
        assert!(CRYPTO_ADDRESSES.iter().all(|entry| coin_image(entry.coin).is_some()));
    }
}
