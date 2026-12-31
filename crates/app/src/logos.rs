//! The logos of the companies that mail comes from.
//!
//! Asked for once for each company, by its domain, when a message from it is
//! first on screen, and kept on disk: whoever serves the logo learns that
//! somebody here gets their mail, and nothing about a message, or when it was
//! read. Nobody is asked about a mailbox provider, whose domain says nothing
//! of the sender, or for mail in Junk, which may be pretending.
//!
//! `peakmail_net::logo` knows where to look. This keeps what was found, and
//! makes it into the round picture that takes the place of the initials.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt;
use nsh_core::svg;
use peakmail_core::{Envelope, MailboxRole};

use crate::ui::prelude::*;
use crate::ui::{Context, ImageFormat, Picture, px};
use crate::workspace::Workspace;

/// How wide a kept logo is: an avatar on a screen at three times the size.
const SIDE: usize = 96;
/// Narrower than this, an icon is a blur in an avatar.
const LEAST: usize = 32;
/// The largest file worth reading for one.
const MAX_BYTES: usize = 512 * 1024;
/// How long to let rows go by before asking about whoever is in them.
const PAUSE: Duration = Duration::from_millis(300);
/// How many companies are asked about at once.
const AT_ONCE: usize = 4;
/// How many wait to be asked about. A list scrolled through shows more than
/// anybody looked at, and those seen last are the ones on screen.
const MOST_WAITING: usize = 40;
/// How long a logo is good for, and the answer that there is none.
const KEPT: Duration = Duration::from_secs(60 * 24 * 60 * 60);
const NONE_KEPT: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// How long to leave a company alone that could not be asked about.
const AGAIN: Duration = Duration::from_secs(10 * 60);

enum Known {
    /// Waiting for an answer.
    Asked,
    Logo(Arc<Picture>),
    Nothing,
    /// Not answered, at this time.
    Failed(Instant),
}

#[derive(Default)]
pub struct Logos {
    known: RefCell<HashMap<String, Known>>,
    waiting: RefCell<Vec<String>>,
    /// Whether something will come for those waiting.
    coming: Cell<bool>,
    /// Goes up with every logo that comes, which the list is drawn again for.
    pub revision: u64,
}

impl Logos {
    /// The logo of a company, if it is here. If nobody knows yet, it is put
    /// down to be asked about.
    fn of(&self, company: &str) -> Option<Arc<Picture>> {
        let mut known = self.known.borrow_mut();
        match known.get(company) {
            Some(Known::Logo(picture)) => return Some(picture.clone()),
            Some(Known::Asked | Known::Nothing) => return None,
            Some(Known::Failed(at)) if at.elapsed() < AGAIN => return None,
            Some(Known::Failed(_)) | None => {}
        }
        known.insert(company.to_string(), Known::Asked);
        let mut waiting = self.waiting.borrow_mut();
        waiting.push(company.to_string());
        if waiting.len() > MOST_WAITING {
            // As if never seen, so that it is put down again when it is.
            known.remove(&waiting.remove(0));
        }
        None
    }

    fn answered(&mut self, company: String, answer: Known) {
        self.revision += u64::from(matches!(answer, Known::Logo(_)));
        self.known.get_mut().insert(company, answer);
    }
}

/// The company whose logo stands for the sender of a message.
fn company(domain: &str) -> Option<String> {
    let company = peakmail_net::logo::organisation(domain)?;
    (!crate::clients::is_freemail(&company)).then_some(company)
}

impl Workspace {
    /// The logo to show for whoever sent `envelope`.
    pub(crate) fn sender_logo(&self, envelope: &Envelope, cx: &mut Context<Self>) -> Option<Arc<Picture>> {
        if !self.settings.sender_logos || self.settings.demo || cfg!(test) {
            return None;
        }
        let role = self.mailboxes.iter().find(|m| m.id == envelope.mailbox_id).map(|m| m.role);
        if role == Some(MailboxRole::Junk) {
            return None;
        }
        let logo = self.logos.of(&company(&envelope.from.domain()?)?);
        if !self.logos.waiting.borrow().is_empty() && !self.logos.coming.replace(true) {
            let folder = self.logo_folder();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(PAUSE).await;
                    let Ok(companies) = this.update(cx, |this, _| {
                        let companies = this.logos.waiting.take();
                        this.logos.coming.set(!companies.is_empty());
                        companies
                    }) else {
                        return;
                    };
                    if companies.is_empty() {
                        return;
                    }
                    let executor = cx.background_executor().clone();
                    // The ones seen last first.
                    let mut answers = futures::stream::iter(companies.into_iter().rev())
                        .map(|company| {
                            let folder = folder.clone();
                            executor.spawn(async move {
                                let answer = look_up(&folder, &company).await;
                                (company, answer)
                            })
                        })
                        .buffer_unordered(AT_ONCE);
                    while let Some((company, answer)) = answers.next().await {
                        let shown = this.update(cx, |this, cx| {
                            let here = matches!(answer, Known::Logo(_));
                            this.logos.answered(company, answer);
                            if here {
                                cx.notify();
                            }
                        });
                        if shown.is_err() {
                            return;
                        }
                    }
                }
            })
            .detach();
        }
        logo
    }

    /// Beside the mailbox, like everything else that belongs to it.
    fn logo_folder(&self) -> PathBuf {
        self.store
            .path()
            .and_then(Path::parent)
            .map_or_else(peakmail_core::paths::data_dir, Path::to_path_buf)
            .join("logos")
    }

    /// The file of a sender's logo, for a notification. Only one that is here:
    /// a notification does not wait for a company to answer.
    pub(crate) fn logo_file(&self, addr: &str) -> Option<PathBuf> {
        if !self.settings.sender_logos || self.settings.demo {
            return None;
        }
        let (_, domain) = addr.rsplit_once('@')?;
        kept_file(&self.logo_folder(), &company(&domain.to_ascii_lowercase())?)
    }

    pub(crate) fn toggle_sender_logos(&mut self, cx: &mut Context<Self>) {
        self.settings.sender_logos = !self.settings.sender_logos;
        self.logos.revision += 1;
        self.persist_settings(cx);
        cx.notify();
    }
}

/// A logo as an element, `size` wide.
pub fn round(logo: &Picture, size: f32) -> crate::ui::Img {
    crate::ui::img(logo.source()).size(px(size)).flex_shrink_0()
}

/// Where the logo of a company is kept.
fn file_of(folder: &Path, company: &str) -> PathBuf {
    // With something before it: `con.com` is no name for a file on Windows.
    folder.join(format!("_{company}.png"))
}

/// The file with the logo of a company, if it is here. An empty one says that
/// the company has none.
fn kept_file(folder: &Path, company: &str) -> Option<PathBuf> {
    let file = file_of(folder, company);
    std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() > 0).then_some(file)
}

/// From the disk if it is there and not too old, else from its owner.
async fn look_up(folder: &Path, company: &str) -> Known {
    let file = file_of(folder, company);
    let known = |bytes: Vec<u8>| match bytes.is_empty() {
        true => Known::Nothing,
        false => Known::Logo(Arc::new(Picture::new(ImageFormat::Png, &bytes))),
    };
    let kept = std::fs::read(&file).ok();
    if let Some(bytes) = &kept {
        let age = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .unwrap_or_default();
        if age < if bytes.is_empty() { NONE_KEPT } else { KEPT } {
            return known(bytes.clone());
        }
    }
    match fetch(company).await {
        Ok(found) => {
            let bytes = found.unwrap_or_default();
            let written = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, &bytes));
            if let Err(e) = written {
                log::warn!("could not keep the logo of {company}: {e}");
            }
            known(bytes)
        }
        Err(e) => {
            log::debug!("no answer about the logo of {company}: {e:#}");
            kept.map_or_else(|| Known::Failed(Instant::now()), known)
        }
    }
}

/// The logo as it is kept, or `None` if the company has none that can be used.
async fn fetch(company: &str) -> anyhow::Result<Option<Vec<u8>>> {
    const PATIENCE: Duration = Duration::from_secs(20);
    let places = peakmail_net::logo::places(company).await?;
    let mut unanswered = None;
    for address in places.published.iter().chain(&places.site) {
        let request = peakmail_net::http::fetch_status(address, "image/*", MAX_BYTES);
        let patience = async {
            smol::Timer::after(PATIENCE).await;
            anyhow::bail!("{address} took too long")
        };
        match smol::future::or(request, patience).await {
            Ok((200..300, bytes)) => {
                if let Some(logo) = read(&bytes).and_then(|image| image.round()) {
                    return Ok(Some(logo));
                }
            }
            Ok(_) => {}
            // Many websites have nothing under one of their two names. A logo
            // that was said to be somewhere is worth asking for again.
            Err(e) if places.published.as_ref() == Some(address) => unanswered = Some(e),
            Err(e) => log::debug!("{address}: {e:#}"),
        }
    }
    unanswered.map_or(Ok(None), Err)
}

/// A picture of any size: red, green, blue and alpha, not multiplied.
struct Pixels {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

/// Reads a logo in the formats companies and websites keep them in.
fn read(bytes: &[u8]) -> Option<Pixels> {
    if bytes.starts_with(&[0, 0, 1, 0]) {
        return read_icon(bytes);
    }
    if bytes.starts_with(b"\x89PNG") {
        return read_png(bytes);
    }
    if !svg::sniff(bytes) {
        return None;
    }
    // NSH's reader takes nothing from outside the file, and has its limits.
    let drawn = svg::rasterize(bytes, 2 * SIDE as u32).ok()?;
    let mut rgba = drawn.pixels;
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha > 0 {
            for part in &mut pixel[..3] {
                *part = (u32::from(*part) * 255 / alpha).min(255) as u8;
            }
        }
    }
    Some(Pixels { width: drawn.width as usize, height: drawn.height as usize, rgba })
}

fn read_png(bytes: &[u8]) -> Option<Pixels> {
    const WIDEST: u32 = 1024;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().ok()?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width > WIDEST || height > WIDEST {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => pixels,
        png::ColorType::GrayscaleAlpha => {
            pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
        }
        _ => return None,
    };
    Some(Pixels { width: width as usize, height: height as usize, rgba })
}

/// The largest picture in an `.ico`.
fn read_icon(bytes: &[u8]) -> Option<Pixels> {
    let count = usize::from(u16::from_le_bytes([*bytes.get(4)?, *bytes.get(5)?]));
    let mut entries: Vec<&[u8]> = bytes.get(6..)?.chunks_exact(16).take(count).collect();
    // Nought stands for 256. Then by how many colours it has.
    entries.sort_by_key(|e| std::cmp::Reverse((e[0].wrapping_sub(1), u16::from_le_bytes([e[6], e[7]]))));
    entries.iter().find_map(|entry| {
        let number = |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]) as usize;
        let data = bytes.get(number(12)..number(12).checked_add(number(8))?)?;
        match data.starts_with(b"\x89PNG") {
            true => read_png(data),
            false => read_bitmap(data),
        }
    })
}

/// A bitmap as icons have them: from the bottom up, and after the colours one
/// bit for each pixel that is clear.
fn read_bitmap(data: &[u8]) -> Option<Pixels> {
    let long = |at: usize| Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize);
    let (header, width, height) = (long(0)?, long(4)?, long(8)? / 2);
    let bits = usize::from(u16::from_le_bytes([*data.get(14)?, *data.get(15)?]));
    let packed = long(16)?;
    if !(1..=256).contains(&width) || !(1..=256).contains(&height) || packed != 0 || header > 256 {
        return None;
    }
    let colours = match (bits, long(32)?) {
        (1 | 4 | 8, 0) => 1 << bits,
        (1 | 4 | 8, some) => some.min(256),
        (24 | 32, _) => 0,
        _ => return None,
    };
    let palette = data.get(header..header + 4 * colours)?;
    let start = header + 4 * colours;
    let row = (width * bits).div_ceil(32) * 4;
    let mask_row = width.div_ceil(32) * 4;

    let mut rgba = Vec::with_capacity(4 * width * height);
    for y in (0..height).rev() {
        let line = data.get(start + y * row..start + (y + 1) * row)?;
        let mask = start + height * row + y * mask_row;
        for x in 0..width {
            let bgr = match bits {
                24 | 32 => line.get(x * bits / 8..)?,
                _ => {
                    let byte = line[x * bits / 8];
                    let shift = 8 - bits - x * bits % 8;
                    let index = usize::from(byte >> shift) & ((1 << bits) - 1);
                    palette.get(4 * index..)?
                }
            };
            let alpha = match bits {
                32 => bgr[3],
                // Some leave the mask out, and then all of it is drawn.
                _ if data.get(mask + x / 8).is_some_and(|m| m >> (7 - x % 8) & 1 == 1) => 0,
                _ => 255,
            };
            rgba.extend([bgr[2], bgr[1], bgr[0], alpha]);
        }
    }
    // Made by a program that knew nothing of alpha in 32 bits.
    if bits == 32 && rgba.chunks_exact(4).all(|p| p[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some(Pixels { width, height, rgba })
}

impl Pixels {
    /// The mean of what is in a box of the picture, in premultiplied parts of
    /// one. Outside of the picture there is nothing.
    fn mean(&self, x: (f32, f32), y: (f32, f32)) -> [f32; 4] {
        let span = |(from, to): (f32, f32), most: usize| {
            let first = from.max(0.).floor() as usize;
            let last = (to.min(most as f32).ceil().max(0.) as usize).min(most);
            (first.min(last)..last).map(move |at| (at, to.min(at as f32 + 1.) - from.max(at as f32)))
        };
        let mut sum = [0.; 4];
        for (row, tall) in span(y, self.height) {
            for (column, wide) in span(x, self.width) {
                let pixel = &self.rgba[4 * (row * self.width + column)..][..4];
                let alpha = f32::from(pixel[3]) / 255. * tall * wide;
                for (total, part) in sum.iter_mut().zip(&pixel[..3]) {
                    *total += f32::from(*part) / 255. * alpha;
                }
                sum[3] += alpha;
            }
        }
        let area = (x.1 - x.0) * (y.1 - y.0);
        sum.map(|total| total / area)
    }

    /// The logo cut to a circle, as a PNG of [`SIDE`]. `None` for one that
    /// would show as a blur, a sliver, or nothing.
    fn round(&self) -> Option<Vec<u8>> {
        let (width, height) = (self.width, self.height);
        if width.min(height) < LEAST || width.max(height) > 2 * width.min(height) {
            return None;
        }
        // One drawn to its corners is cut by the circle, as its owner expects.
        // Anything else is a shape, and goes inside of it on white.
        let corner = |x: usize, y: usize| self.rgba[4 * (y * width + x) + 3] > 200;
        let full = width == height
            && corner(0, 0)
            && corner(width - 1, 0)
            && corner(0, height - 1)
            && corner(width - 1, height - 1);
        let share = if full { 1. } else { 0.68 };
        // Picture pixels to one of the logo.
        let step = width.max(height) as f32 / (SIDE as f32 * share);
        let left = (width as f32 - SIDE as f32 * step) / 2.;
        let top = (height as f32 - SIDE as f32 * step) / 2.;

        let mut out = Vec::with_capacity(4 * SIDE * SIDE);
        let mut seen = false;
        let middle = SIDE as f32 / 2.;
        for y in 0..SIDE {
            for x in 0..SIDE {
                let from = (left + x as f32 * step, top + y as f32 * step);
                let [r, g, b, a] = self.mean((from.0, from.0 + step), (from.1, from.1 + step));
                let on_white = [r, g, b].map(|part| (part + 1. - a).clamp(0., 1.));
                seen |= on_white.iter().any(|part| *part < 0.85);
                let away = (x as f32 + 0.5 - middle).hypot(y as f32 + 0.5 - middle);
                let inside = (middle - away + 0.5).clamp(0., 1.);
                out.extend(on_white.map(|part| (part * 255.).round() as u8));
                out.push((inside * 255.).round() as u8);
            }
        }
        // White on nothing, made for a dark page.
        if !seen {
            return None;
        }

        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, SIDE as u32, SIDE as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&out).ok()?;
        writer.finish().ok()?;
        Some(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(side: usize, colour: [u8; 4]) -> Pixels {
        Pixels { width: side, height: side, rgba: colour.repeat(side * side) }
    }

    fn at(logo: &[u8], x: usize, y: usize) -> [u8; 4] {
        let pixels = read_png(logo).unwrap();
        assert_eq!((pixels.width, pixels.height), (SIDE, SIDE));
        pixels.rgba[4 * (y * SIDE + x)..][..4].try_into().unwrap()
    }

    #[test]
    fn a_full_square_is_cut_to_a_circle() {
        let logo = plain(180, [200, 30, 40, 255]).round().unwrap();
        assert_eq!(at(&logo, 48, 48), [200, 30, 40, 255]);
        assert_eq!(at(&logo, 48, 1), [200, 30, 40, 255], "up to the edge");
        assert_eq!(at(&logo, 1, 1)[3], 0, "and nothing in the corner");
    }

    #[test]
    fn a_shape_on_nothing_goes_on_white() {
        let mut shape = plain(64, [0, 0, 0, 0]);
        for y in 8..56 {
            for x in 8..56 {
                shape.rgba[4 * (y * 64 + x)..][..4].copy_from_slice(&[10, 20, 30, 255]);
            }
        }
        let logo = shape.round().unwrap();
        assert_eq!(at(&logo, 48, 48), [10, 20, 30, 255]);
        assert_eq!(at(&logo, 48, 4), [255, 255, 255, 255]);
    }

    #[test]
    fn what_would_not_be_seen_is_no_logo() {
        assert!(plain(64, [255, 255, 255, 120]).round().is_none(), "white on white");
        assert!(plain(16, [0, 0, 0, 255]).round().is_none(), "too small");
        let banner = Pixels { width: 300, height: 60, rgba: vec![9; 4 * 300 * 60] };
        assert!(banner.round().is_none(), "a banner");
    }

    /// An icon with one picture: four pixels square, 8 bits to a pixel.
    #[test]
    fn an_old_icon_with_a_palette_and_a_mask_is_read() {
        let mut picture = Vec::new();
        for n in [40u32, 4, 8] {
            picture.extend(n.to_le_bytes());
        }
        picture.extend([1, 0, 8, 0]);
        for n in [0u32, 0, 0, 0, 2, 0] {
            picture.extend(n.to_le_bytes());
        }
        // Blue, green, red.
        picture.extend([1, 2, 3, 0, 40, 50, 60, 0]);
        picture.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // The last row is the top one.
        picture.extend([1, 0, 0, 0]);
        picture.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        picture.extend([0b0001_0000, 0, 0, 0]);
        let mut icon = vec![0, 0, 1, 0, 1, 0, 4, 4, 2, 0, 1, 0, 8, 0];
        icon.extend((picture.len() as u32).to_le_bytes());
        icon.extend(22u32.to_le_bytes());
        icon.extend(&picture);

        let pixels = read(&icon).unwrap();
        assert_eq!((pixels.width, pixels.height), (4, 4));
        assert_eq!(pixels.rgba[..4], [60, 50, 40, 255]);
        assert_eq!(pixels.rgba[4..8], [3, 2, 1, 255]);
        assert_eq!(pixels.rgba[15], 0, "the mask makes the corner clear");
        assert!(read(&icon[..60]).is_none(), "cut short");
    }

    #[test]
    fn a_published_drawing_is_read() {
        let logo = br##"<svg xmlns="http://www.w3.org/2000/svg" version="1.2" baseProfile="tiny-ps" viewBox="0 0 10 10"><title>A</title><rect width="10" height="10" fill="#0a64c8"/></svg>"##;
        let logo = read(logo).unwrap().round().unwrap();
        assert_eq!(at(&logo, 48, 48), [10, 100, 200, 255]);
    }

    #[test]
    fn a_company_is_put_down_once_and_the_last_seen_are_kept() {
        let mut logos = Logos::default();
        assert!(logos.of("a.com").is_none() && logos.of("a.com").is_none());
        assert_eq!(logos.waiting.borrow().len(), 1);
        for n in 0..MOST_WAITING {
            logos.of(&format!("b{n}.com"));
        }
        assert_eq!(logos.waiting.borrow().len(), MOST_WAITING);
        assert!(!logos.waiting.borrow().contains(&"a.com".to_string()));
        logos.waiting.take();
        logos.of("a.com");
        assert_eq!(*logos.waiting.borrow(), ["a.com"], "seen again, it is asked about again");

        logos.answered("a.com".into(), Known::Nothing);
        assert_eq!(logos.revision, 0, "nothing to draw again for");
        logos.waiting.take();
        logos.of("a.com");
        assert!(logos.waiting.borrow().is_empty());
    }

    #[test]
    fn nobody_is_asked_about_a_mailbox_provider() {
        assert_eq!(company("gmail.com"), None);
        assert_eq!(company("mail.openai.com").as_deref(), Some("openai.com"));
    }
}
