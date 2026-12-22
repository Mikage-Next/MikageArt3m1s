// SPDX-License-Identifier: GPL-3.0-or-later
//! The Host's fallback fonts.

use super::GlyphTextRenderer;
use ab_glyph::{Font, FontArc};
use std::sync::Arc;

impl GlyphTextRenderer {
    pub(crate) fn set_fallback_fonts(&mut self, fonts: &[Arc<[u8]>]) {
        self.fallbacks.clear();
        for bytes in fonts {
            match FontArc::try_from_vec(bytes.to_vec()) {
                Ok(font) => {
                    // Its own generation keeps its glyphs apart in the atlas cache.
                    self.next_font_generation = self.next_font_generation.wrapping_add(1);
                    self.fallbacks.push((font, self.next_font_generation));
                }
                Err(error) => {
                    crate::core_warn!("[text] unreadable fallback font: {error}");
                }
            }
        }
    }

    /// Draw with the first fallback font from now on.
    pub(crate) fn select_fallback_primary(&mut self) -> bool {
        let Some((font, generation)) = self.fallbacks.first() else {
            return false;
        };
        self.font = Some(font.clone());
        self.font_generation = *generation;
        true
    }

    /// The font that draws `c`: the current one unless only a fallback has it.
    pub(super) fn font_for(&self, c: char) -> Option<(FontArc, u64)> {
        let current = self.font.as_ref()?;
        if current.glyph_id(c).0 == 0
            && !c.is_control()
            && let Some((font, generation)) = self
                .fallbacks
                .iter()
                .find(|(font, _)| font.glyph_id(c).0 != 0)
        {
            return Some((font.clone(), *generation));
        }
        Some((current.clone(), self.font_generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs two font files: one lacking `ART3M1S_TEST_CHAR` (default U+2603)
    /// and one that has it.
    #[test]
    fn missing_glyphs_come_from_the_fallback_font() {
        let (Ok(primary), Ok(fallback)) = (
            std::env::var("ART3M1S_TEST_FONT"),
            std::env::var("ART3M1S_TEST_FALLBACK_FONT"),
        ) else {
            eprintln!("skipped: ART3M1S_TEST_FONT and ART3M1S_TEST_FALLBACK_FONT are unset");
            return;
        };
        let c = std::env::var("ART3M1S_TEST_CHAR")
            .ok()
            .and_then(|s| s.chars().next())
            .unwrap_or('\u{2603}');
        let mut renderer = GlyphTextRenderer::new();
        renderer
            .set_font_owned(std::fs::read(primary).unwrap())
            .unwrap();
        let own = renderer.font_generation;
        assert_eq!(renderer.font.as_ref().unwrap().glyph_id(c).0, 0);
        renderer.set_fallback_fonts(&[std::fs::read(fallback).unwrap().into()]);
        assert_ne!(renderer.font_for(c).unwrap().1, own);
        assert_eq!(renderer.font_for('a').unwrap().1, own);
        let glyph = renderer.rasterize_glyph(c, 32.0).unwrap();
        assert!(glyph.width > 0.0);
    }
}
