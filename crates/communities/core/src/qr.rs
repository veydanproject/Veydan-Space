// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md
// Copied from crates/messenger/groups/src/qr.rs at 1f2ef31d, then changed for channels.

//! A channel link as a QR code. The picture is drawn here so that every
//! host shows the same one; reading a code is the host's business.

use messenger_core::{MessengerError, Result};

/// Links are a few hundred characters; more than this is not a link.
pub const MAX_QR_CHARS: usize = 1_200;

/// SVG of the code as every code of the app is drawn
/// (`messenger_links::qr`): a white card, a disc in the middle for the
/// logo of the product, whatever the theme of the host.
pub fn link_svg(link: &str) -> Result<String> {
    if link.is_empty() || link.len() > MAX_QR_CHARS {
        return Err(MessengerError::Invalid("channel_link_too_long".into()));
    }
    messenger_links::qr::svg(link).ok_or_else(|| MessengerError::Invalid("qr: data too long".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_becomes_a_picture() {
        let link = format!("veydan://channel/{}?r=wss%3A%2F%2Frelay.example&o={}&s={}&e=0", "ab".repeat(32), "cd".repeat(32), "A".repeat(43));
        let svg = link_svg(&link).unwrap();
        assert!(svg.starts_with("<svg") && svg.contains(r#"<circle class="logo""#));
        assert!(link_svg("").is_err());
        assert!(link_svg(&"x".repeat(MAX_QR_CHARS + 1)).is_err());
    }
}
