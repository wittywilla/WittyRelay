// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay code (see [`wittyrelay_code`]) and its QR picture.

pub use wittyrelay_code::*;

/// The code as a QR picture made of text, for a terminal: two dots to a character, light on dark or dark on light
/// alike, as the light border is drawn too.
pub fn qr_text(code: &str) -> Option<String> {
    let qr = qrcode::QrCode::with_error_correction_level(code, qrcode::EcLevel::L).ok()?;
    Some(
        qr.render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Dark)
            .light_color(qrcode::render::unicode::Dense1x2::Light)
            .build(),
    )
}

/// The code as a QR picture for a page.
pub fn qr_svg(code: &str) -> Option<String> {
    let qr = qrcode::QrCode::with_error_correction_level(code, qrcode::EcLevel::L).ok()?;
    let svg = qr
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(240, 240)
        .build();
    // Without the line that starts a file: it goes into a page.
    Some(
        svg.find("<svg")
            .map_or(svg.clone(), |at| svg[at..].to_owned()),
    )
}
