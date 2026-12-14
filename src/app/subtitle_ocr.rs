//! A picture subtitle turned back into words with Windows' own text recognition, so it can be drawn again
//! in the chosen font at the screen's resolution. Where recognition is missing or fails, the picture is kept.

#[cfg(windows)]
use std::sync::OnceLock;

use alptra_player::SubtitleBitmap;

/// The words of a subtitle picture; None where they could not be read. Blocks: run it off the window.
pub fn recognize(bitmap: &SubtitleBitmap) -> Option<String> {
    if bitmap.width < 1 || bitmap.height < 1 {
        return None;
    }
    // Alpha flattened onto black: bright letters on a plain dark ground, without the broadcast's edge.
    let mut opaque = vec![0u8; bitmap.bgra.len()];
    for (to, from) in opaque.chunks_exact_mut(4).zip(bitmap.bgra.chunks_exact(4)) {
        let alpha = from[3] as f32 / 255.0;
        to[0] = (from[0] as f32 * alpha) as u8;
        to[1] = (from[1] as f32 * alpha) as u8;
        to[2] = (from[2] as f32 * alpha) as u8;
        to[3] = 255;
    }
    match read(&opaque, bitmap.width as i32, bitmap.height as i32) {
        Ok(text) => looks_like_subtitle(&text).then_some(text),
        Err(e) => {
            log::info!("subtitle OCR failed: {e}");
            None
        }
    }
}

#[cfg(windows)]
fn engine() -> Option<&'static windows::Media::Ocr::OcrEngine> {
    use windows::Media::Ocr::OcrEngine;
    static ENGINE: OnceLock<Option<OcrEngine>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let made = (|| -> windows::core::Result<OcrEngine> {
                let languages = OcrEngine::AvailableRecognizerLanguages()?;
                let turkish = (0..languages.Size()?).filter_map(|i| languages.GetAt(i).ok()).find(|language| {
                    language.LanguageTag().is_ok_and(|tag| tag.to_string().to_ascii_lowercase().starts_with("tr"))
                });
                match turkish {
                    Some(language) => OcrEngine::TryCreateFromLanguage(&language),
                    None => OcrEngine::TryCreateFromUserProfileLanguages(),
                }
            })();
            match made {
                Ok(engine) => {
                    let tag = engine.RecognizerLanguage().and_then(|l| l.LanguageTag()).map(|t| t.to_string());
                    log::info!("subtitle OCR: {} recognizer", tag.unwrap_or_default());
                    Some(engine)
                }
                Err(e) => {
                    log::info!("subtitle OCR: no installed recognizer ({e})");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(windows)]
fn read(bgra: &[u8], width: i32, height: i32) -> Result<String, String> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Security::Cryptography::CryptographicBuffer;

    let Some(engine) = engine() else { return Ok(String::new()) };
    let run = || -> windows::core::Result<String> {
        let buffer = CryptographicBuffer::CreateFromByteArray(bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            width,
            height,
            BitmapAlphaMode::Ignore,
        )?;
        let result = engine.RecognizeAsync(&bitmap)?.get()?;
        let lines = result.Lines()?;
        let mut text = Vec::new();
        for i in 0..lines.Size()? {
            text.push(lines.GetAt(i)?.Text()?.to_string().trim().to_owned());
        }
        Ok(text.join("\n").trim().to_owned())
    };
    run().map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn read(_: &[u8], _: i32, _: i32) -> Result<String, String> {
    Ok(String::new())
}

/// Mostly letters and digits, and neither a scrap nor a page.
pub fn looks_like_subtitle(text: &str) -> bool {
    let length = text.chars().count();
    if !(2..=500).contains(&length) {
        return false;
    }
    let letters = text.chars().filter(|c| c.is_alphanumeric()).count();
    let visible = text.chars().filter(|c| !c.is_whitespace()).count();
    letters >= 2 && letters * 2 >= visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_reads_as_a_subtitle() {
        assert!(looks_like_subtitle("Merhaba dünya"));
        assert!(looks_like_subtitle("Ne?\n- Evet."));
        assert!(!looks_like_subtitle("a"));
        assert!(!looks_like_subtitle("-- ~~ ## !!"));
        assert!(!looks_like_subtitle(&"x".repeat(501)));
    }
}
