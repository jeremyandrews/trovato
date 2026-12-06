//! Lossless image metadata removal, at segment and chunk level.
//!
//! [`strip`] never decodes or re-encodes pixels: it walks the container
//! (JPEG segments, PNG chunks, WebP RIFF chunks, GIF blocks) with bounds checked
//! reads and copies through everything it does not remove. A file it cannot walk
//! to the end is refused as an [`UploadRejected::Type`]: it is never stored
//! unstripped.
//!
//! What goes, per format, under [`MetadataPolicy::Strip`]:
//!
//! - JPEG: every `APPn` segment except `APP2` ICC and `APP14` Adobe, and every
//!   `COM`. When the original had an Orientation other than 1, a minimal EXIF
//!   holding only that tag is written back.
//! - PNG: `tEXt`, `iTXt`, `zTXt`, `eXIf`, `tIME`. `iCCP` and every critical and
//!   other ancillary chunk stay, CRCs untouched.
//! - WebP: `EXIF` and `XMP ` chunks, their `VP8X` flag bits cleared, the RIFF
//!   size fixed.
//! - GIF: comment extensions and application extensions other than
//!   `NETSCAPE2.0` (animation looping).
//!
//! [`MetadataPolicy::KeepWithoutLocation`] keeps the rest but removes the GPS
//! IFD and its pointer from EXIF, the IPTC location datasets, and the XMP
//! packet entirely (it routinely repeats GPS). [`MetadataPolicy::KeepAll`]
//! returns the bytes unchanged.

use anyhow::Result;

use super::service::UploadRejected;

/// What the site does with the metadata of an image it stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataPolicy {
    /// Remove EXIF, GPS, XMP, IPTC, comments and text. The default.
    Strip,
    /// Keep metadata, remove the location in it.
    KeepWithoutLocation,
    /// Keep every byte as uploaded.
    KeepAll,
}

impl MetadataPolicy {
    /// The policy a site's two settings name: `file_metadata_policy`
    /// (`strip`, `uploader_choice`, `keep`) and `file_metadata_keep_location`.
    /// An absent or unrecognised value strips. `uploader_choice` strips too
    /// until the per upload choice is wired.
    pub fn from_settings(policy: Option<&str>, keep_location: bool) -> Self {
        match (policy, keep_location) {
            (Some("keep"), true) => Self::KeepAll,
            (Some("keep"), false) => Self::KeepWithoutLocation,
            _ => Self::Strip,
        }
    }
}

type Parsed<T> = std::result::Result<T, &'static str>;

/// A format's walker: bytes in, the bytes to store out.
type Stripper = fn(&[u8], MetadataPolicy) -> Parsed<Vec<u8>>;

/// The one mapping from a type to the code that strips it: [`strip`] runs it
/// and [`has_stripper`] asks it, so a type cannot pass the guard without a
/// parser.
fn stripper_for(mime: &str) -> Option<Stripper> {
    match mime {
        "image/jpeg" => Some(jpeg),
        "image/png" => Some(png),
        "image/webp" => Some(webp),
        "image/gif" => Some(gif),
        _ => None,
    }
}

/// Whether [`strip`] knows `mime`.
///
/// A unit test requires this of every `image/*` entry of
/// [`super::ALLOWED_MIME_TYPES`], so allowing a new image type fails the build
/// until it gets a stripper.
pub fn has_stripper(mime: &str) -> bool {
    stripper_for(mime).is_some()
}

fn run(stripper: Stripper, bytes: &[u8], policy: MetadataPolicy) -> Result<Vec<u8>> {
    stripper(bytes, policy).map_err(|reason| {
        UploadRejected::Type(format!(
            "The image is malformed ({reason}) and was not stored"
        ))
        .into()
    })
}

/// `bytes` of type `mime` with its metadata removed as `policy` says.
///
/// Lossless. A type with no stripper is returned unchanged (only images are
/// ever asked); a malformed image is an [`UploadRejected::Type`] error, under
/// every policy: even bytes kept as uploaded are first walked to their end.
pub fn strip(mime: &str, bytes: &[u8], policy: MetadataPolicy) -> Result<Vec<u8>> {
    let Some(stripper) = stripper_for(mime) else {
        return Ok(bytes.to_vec());
    };
    if policy == MetadataPolicy::KeepAll {
        validate(mime, bytes)?;
        return Ok(bytes.to_vec());
    }
    run(stripper, bytes, policy)
}

/// Walk `bytes` of type `mime` to their end, refusing a malformed image as an
/// [`UploadRejected::Type`], without keeping the result.
pub fn validate(mime: &str, bytes: &[u8]) -> Result<()> {
    match stripper_for(mime) {
        Some(stripper) => run(stripper, bytes, MetadataPolicy::Strip).map(drop),
        None => Ok(()),
    }
}

/// `len` bytes of `data` from `at`, or an error when they are not there.
fn take(data: &[u8], at: usize, len: usize) -> Parsed<&[u8]> {
    let end = at.checked_add(len).ok_or("length overflow")?;
    data.get(at..end).ok_or("truncated")
}

fn be16(data: &[u8], at: usize) -> Parsed<usize> {
    let b = take(data, at, 2)?;
    Ok(usize::from(u16::from_be_bytes([b[0], b[1]])))
}

// =============================================================================
// JPEG
// =============================================================================

fn jpeg(data: &[u8], policy: MetadataPolicy) -> Parsed<Vec<u8>> {
    if take(data, 0, 2)? != [0xFF, 0xD8] {
        return Err("not a JPEG");
    }
    let keep_metadata = policy == MetadataPolicy::KeepWithoutLocation;
    let mut orientation = None;
    let mut out = Vec::with_capacity(data.len());
    out.extend([0xFF, 0xD8]);
    let mut at = 2;
    let mut saw_scan = false;
    // Every marker is handled the same wherever it sits, so metadata between
    // the scans of a progressive file goes as well.
    loop {
        // Skip fill bytes.
        while data.get(at) == Some(&0xFF) && data.get(at + 1) == Some(&0xFF) {
            at += 1;
        }
        let head = take(data, at, 2)?;
        if head[0] != 0xFF {
            return Err("expected a marker");
        }
        let marker = head[1];
        match marker {
            0xD9 => {
                if !saw_scan {
                    return Err("no image data");
                }
                // Anything after the end of image is not part of the image.
                out.extend(head);
                break;
            }
            0x00 => return Err("expected a marker"),
            // Standalone markers carry no length.
            0x01 | 0xD0..=0xD8 => {
                out.extend(head);
                at += 2;
                continue;
            }
            _ => {}
        }
        let len = be16(data, at + 2)?;
        if len < 2 {
            return Err("bad segment length");
        }
        let payload = take(data, at + 4, len - 2)?;
        let whole = take(data, at, 2 + len)?;
        at += 2 + len;
        if marker == 0xDA {
            // Start of scan: the entropy coded data runs to the next marker.
            out.extend(whole);
            saw_scan = true;
            let end = scan_end(data, at)?;
            out.extend(&data[at..end]);
            at = end;
        } else if matches!(marker, 0xE0..=0xEF | 0xFE) {
            match jpeg_metadata_segment(marker, payload, keep_metadata, &mut orientation) {
                Kept::Drop => {}
                Kept::AsIs => out.extend(whole),
                Kept::Replace(p) => out.extend(segment_bytes(marker, &p)?),
            }
        } else {
            out.extend(whole);
        }
    }
    // A minimal EXIF holding only a non-trivial Orientation, right after SOI.
    if !keep_metadata && let Some(o) = orientation.filter(|o| *o != 1) {
        out.splice(2..2, segment_bytes(0xE1, &minimal_exif(o))?);
    }
    Ok(out)
}

/// The offset of the marker that ends the entropy coded data starting at `at`.
fn scan_end(data: &[u8], mut at: usize) -> Parsed<usize> {
    while let Some(pos) = data[at..].iter().position(|b| *b == 0xFF) {
        at += pos;
        match data.get(at + 1) {
            // A stuffed byte or a restart marker belongs to the scan.
            Some(0x00 | 0xD0..=0xD7) => at += 2,
            // Fill before a marker.
            Some(0xFF) => at += 1,
            Some(_) => return Ok(at),
            None => break,
        }
    }
    Err("truncated image data")
}

enum Kept {
    Drop,
    AsIs,
    Replace(Vec<u8>),
}

fn segment_bytes(marker: u8, payload: &[u8]) -> Parsed<Vec<u8>> {
    let len = u16::try_from(payload.len() + 2).map_err(|_| "segment too long")?;
    let mut out = vec![0xFF, marker];
    out.extend(len.to_be_bytes());
    out.extend(payload);
    Ok(out)
}

/// Decide an `APPn` or `COM` segment. Records the Orientation of an EXIF
/// segment in `orientation`.
fn jpeg_metadata_segment(
    marker: u8,
    payload: &[u8],
    keep_metadata: bool,
    orientation: &mut Option<u16>,
) -> Kept {
    if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
        let tiff = &payload[6..];
        if orientation.is_none() {
            *orientation = tiff_orientation(tiff);
        }
        if !keep_metadata {
            return Kept::Drop;
        }
        return match tiff_without_gps(tiff) {
            Some(clean) => {
                let mut p = b"Exif\0\0".to_vec();
                p.extend(clean);
                Kept::Replace(p)
            }
            // An EXIF block that cannot be walked cannot be cleaned of GPS.
            None => Kept::Drop,
        };
    }
    if marker == 0xE2 && payload.starts_with(b"ICC_PROFILE\0") {
        return Kept::AsIs;
    }
    if marker == 0xEE && payload.starts_with(b"Adobe") {
        return Kept::AsIs;
    }
    if !keep_metadata {
        return Kept::Drop;
    }
    match marker {
        // XMP (and any other APP1) is dropped entirely: it repeats GPS.
        0xE1 => Kept::Drop,
        0xED => match iptc_without_location(payload) {
            Some(p) => Kept::Replace(p),
            None => Kept::Drop,
        },
        // JFIF carries a density and no location.
        0xE0 if payload.starts_with(b"JFIF\0") => Kept::AsIs,
        // A comment is text the uploader chose to keep.
        0xFE => Kept::AsIs,
        // Any other application segment is of a kind this does not read, so it
        // cannot be shown to be free of a location.
        _ => Kept::Drop,
    }
}

/// A minimal EXIF payload (after the `Exif\0\0` of an APP1) holding Orientation.
fn minimal_exif(orientation: u16) -> Vec<u8> {
    let mut out = b"Exif\0\0MM\0*\0\0\0\x08".to_vec();
    out.extend([0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
    out.extend(orientation.to_be_bytes());
    out.extend([0, 0, 0, 0, 0, 0]);
    out
}

// ----- IPTC (APP13 Photoshop resources) --------------------------------------

/// The IPTC location datasets of record 2: sublocation, city, province or
/// state, country code, country name.
const IPTC_LOCATION: [u8; 5] = [92, 90, 95, 100, 101];

/// A Photoshop APP13 payload with the IPTC location datasets removed, or
/// `None` when it cannot be walked.
fn iptc_without_location(payload: &[u8]) -> Option<Vec<u8>> {
    const HEAD: &[u8] = b"Photoshop 3.0\0";
    if !payload.starts_with(HEAD) {
        return Some(payload.to_vec());
    }
    let mut out = HEAD.to_vec();
    let mut at = HEAD.len();
    while at < payload.len() {
        if payload.get(at..at + 4)? != b"8BIM" {
            return None;
        }
        let id = u16::from_be_bytes(payload.get(at + 4..at + 6)?.try_into().ok()?);
        let name_len = usize::from(*payload.get(at + 6)?);
        let name_total = (1 + name_len + 1) & !1;
        let size_at = at + 6 + name_total;
        let size = u32::from_be_bytes(payload.get(size_at..size_at + 4)?.try_into().ok()?) as usize;
        let data = payload.get(size_at + 4..size_at + 4 + size)?;
        let padded = size + (size & 1);
        let resource = payload.get(at..size_at + 4 + size)?;
        if matches!(id, 0x0424 | 0x0409 | 0x040C) {
            // XMP and the embedded thumbnails repeat what was removed elsewhere.
            at = size_at + 4 + padded;
            continue;
        }
        if id == 0x0404 {
            let cleaned = iptc_datasets_without_location(data)?;
            out.extend(&resource[..size_at - at]);
            out.extend((cleaned.len() as u32).to_be_bytes());
            out.extend(&cleaned);
            if cleaned.len() % 2 == 1 {
                out.push(0);
            }
        } else {
            out.extend(resource);
            if size % 2 == 1 && payload.len() > size_at + 4 + size {
                out.push(0);
            }
        }
        at = size_at + 4 + padded;
    }
    Some(out)
}

fn iptc_datasets_without_location(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        if *data.get(at)? != 0x1C {
            return None;
        }
        let record = *data.get(at + 1)?;
        let dataset = *data.get(at + 2)?;
        let len_field = u16::from_be_bytes(data.get(at + 3..at + 5)?.try_into().ok()?);
        // An extended dataset keeps the byte count of its length in the low
        // bits and the length itself after them.
        let (head, len) = if len_field & 0x8000 != 0 {
            let width = usize::from(len_field & 0x7FFF);
            if width > 4 {
                return None;
            }
            let bytes = data.get(at + 5..at + 5 + width)?;
            let len = bytes
                .iter()
                .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
            (5 + width, len)
        } else {
            (5, usize::from(len_field))
        };
        let end = at.checked_add(head)?.checked_add(len)?;
        let whole = data.get(at..end)?;
        if !(record == 2 && IPTC_LOCATION.contains(&dataset)) {
            out.extend(whole);
        }
        at = end;
    }
    Some(out)
}

// ----- EXIF / TIFF -----------------------------------------------------------

struct Tiff<'a> {
    data: &'a [u8],
    big: bool,
}

impl<'a> Tiff<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        let big = match data.get(..2)? {
            b"MM" => true,
            b"II" => false,
            _ => return None,
        };
        let t = Self { data, big };
        (t.u16(2)? == 42).then_some(t)
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(at..at + 2)?.try_into().ok()?;
        Some(if self.big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at + 4)?.try_into().ok()?;
        Some(if self.big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    /// The entries of the IFD at `offset`: (offset of the entry, tag).
    fn entries(&self, offset: usize) -> Option<Vec<(usize, u16)>> {
        let count = usize::from(self.u16(offset)?);
        self.data.get(offset..offset + 2 + count * 12 + 4)?;
        Some(
            (0..count)
                .map(|i| {
                    let at = offset + 2 + i * 12;
                    (at, self.u16(at).unwrap_or(0))
                })
                .collect(),
        )
    }
}

/// The Orientation (tag 0x0112) of IFD0, when it is 1 through 8.
fn tiff_orientation(data: &[u8]) -> Option<u16> {
    let tiff = Tiff::new(data)?;
    let ifd0 = tiff.u32(4)? as usize;
    tiff.entries(ifd0)?
        .into_iter()
        .find(|(_, tag)| *tag == 0x0112)
        .and_then(|(at, _)| tiff.u16(at + 8))
        .filter(|o| (1..=8).contains(o))
}

/// A TIFF block with the GPS IFD pointer (0x8825) removed from IFD0, the GPS
/// IFD and the values it points at zeroed so none of its bytes survive, and the
/// thumbnail (IFD1) zeroed with its link, because a thumbnail is a JPEG that may
/// carry a location of its own. Everything else is byte for byte as it was
/// (offsets are untouched), so a reader finds the rest where it always was.
/// `None` when the block cannot be walked.
fn tiff_without_gps(data: &[u8]) -> Option<Vec<u8>> {
    let tiff = Tiff::new(data)?;
    let ifd0 = tiff.u32(4)? as usize;
    let entries = tiff.entries(ifd0)?;
    let count = entries.len();
    let next_at = ifd0 + 2 + count * 12;
    let next_ifd = tiff.u32(next_at)? as usize;
    let mut out = data.to_vec();
    // Ranges to zero. They may overlap, so they are merged before any is
    // cleared: the work is bounded by the size of the block.
    let mut clear: Vec<(usize, usize)> = Vec::new();
    let mut link_start = next_at;
    if let Some(&(gps_entry, _)) = entries.iter().find(|(_, tag)| *tag == 0x8825) {
        let gps_at = tiff.u32(gps_entry + 8)? as usize;
        let gps_entries = tiff.entries(gps_at)?;
        for (at, _) in &gps_entries {
            let ty = tiff.u16(at + 2)?;
            let n = tiff.u32(at + 4)? as usize;
            let size = n.checked_mul(match ty {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            })?;
            if size > 4 {
                let value_at = tiff.u32(at + 8)? as usize;
                clear.push((value_at, value_at.checked_add(size)?));
            }
        }
        clear.push((gps_at, gps_at + 2 + gps_entries.len() * 12 + 4));
        // Remove the pointer entry: shift the later entries up, shrink the count.
        out.copy_within(gps_entry + 12..next_at, gps_entry);
        let new_count = u16::try_from(count - 1).ok()?;
        let bytes = if tiff.big {
            new_count.to_be_bytes()
        } else {
            new_count.to_le_bytes()
        };
        out[ifd0..ifd0 + 2].copy_from_slice(&bytes);
        link_start = next_at - 12;
    }
    if next_ifd != 0
        && let Some(thumb) = tiff.entries(next_ifd)
    {
        let value = |tag: u16| {
            thumb
                .iter()
                .find(|(_, t)| *t == tag)
                .and_then(|(at, _)| tiff.u32(at + 8))
                .map(|v| v as usize)
        };
        if let (Some(start), Some(len)) = (value(0x0201), value(0x0202)) {
            clear.push((start, start.checked_add(len)?));
        }
    }
    // The vacated entry slot and the link to IFD1.
    clear.push((link_start, next_at + 4));
    clear.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in clear {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    for (start, end) in merged {
        out.get(start..end)?;
        out[start..end].fill(0);
    }
    Some(out)
}

// =============================================================================
// PNG
// =============================================================================

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png(data: &[u8], policy: MetadataPolicy) -> Parsed<Vec<u8>> {
    if take(data, 0, 8)? != PNG_SIGNATURE {
        return Err("not a PNG");
    }
    let keep = policy == MetadataPolicy::KeepWithoutLocation;
    let mut out = Vec::with_capacity(data.len());
    out.extend(PNG_SIGNATURE);
    let mut at = 8;
    let mut first = true;
    let mut saw_data = false;
    loop {
        let len = usize::try_from(u32::from_be_bytes(
            take(data, at, 4)?.try_into().map_err(|_| "truncated")?,
        ))
        .map_err(|_| "chunk too long")?;
        let whole = take(data, at, len.checked_add(12).ok_or("chunk too long")?)?;
        let kind: [u8; 4] = whole[4..8].try_into().map_err(|_| "truncated")?;
        if first && &kind != b"IHDR" {
            return Err("the first chunk is not IHDR");
        }
        if first && len != 13 {
            return Err("bad IHDR chunk");
        }
        first = false;
        let body = &whole[8..8 + len];
        // A critical chunk (upper case first letter) must have a valid CRC.
        if kind[0] & 0x20 == 0 {
            let crc = u32::from_be_bytes(whole[8 + len..].try_into().map_err(|_| "truncated")?);
            if crc != crc32(&whole[4..8 + len]) {
                return Err("bad chunk checksum");
            }
        }
        match &kind {
            b"IDAT" => {
                saw_data = true;
                out.extend(whole);
            }
            b"tIME" | b"tEXt" | b"zTXt" | b"iTXt" if !keep => {}
            // Text that carries a location: an XMP packet or a raw profile.
            b"tEXt" | b"zTXt" | b"iTXt" if png_text_is_profile(body) => {}
            b"eXIf" => {
                if keep {
                    match tiff_without_gps(body) {
                        Some(clean) => out.extend(png_chunk(&kind, &clean)),
                        None => return Err("unreadable EXIF"),
                    }
                }
            }
            _ => out.extend(whole),
        }
        at += 12 + len;
        if &kind == b"IEND" {
            break;
        }
    }
    if at != data.len() {
        return Err("data after IEND");
    }
    if !saw_data {
        return Err("no image data");
    }
    Ok(out)
}

/// Whether a PNG text chunk is an XMP packet (`XML:com.adobe.xmp`) or an
/// ImageMagick style raw profile (`Raw profile type exif`, `iptc`, `xmp`),
/// which repeat what an EXIF chunk holds, GPS included.
fn png_text_is_profile(body: &[u8]) -> bool {
    let keyword = body.split(|b| *b == 0).next().unwrap_or(&[]);
    keyword.eq_ignore_ascii_case(b"XML:com.adobe.xmp")
        || keyword.len() >= 16 && keyword[..16].eq_ignore_ascii_case(b"Raw profile type")
}

fn png_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    let mut checked = kind.to_vec();
    checked.extend(body);
    out.extend(&checked);
    out.extend(crc32(&checked).to_be_bytes());
    out
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc = CRC_TABLE[usize::from((crc as u8) ^ *byte)] ^ (crc >> 8);
    }
    !crc
}

fn webp(data: &[u8], policy: MetadataPolicy) -> Parsed<Vec<u8>> {
    if take(data, 0, 4)? != b"RIFF" || take(data, 8, 4)? != b"WEBP" {
        return Err("not a WebP");
    }
    let riff = usize::try_from(u32::from_le_bytes(
        take(data, 4, 4)?.try_into().map_err(|_| "truncated")?,
    ))
    .map_err(|_| "too long")?;
    let end = riff.checked_add(8).ok_or("too long")?;
    if end > data.len() {
        return Err("RIFF size beyond the data");
    }
    let keep = policy == MetadataPolicy::KeepWithoutLocation;
    // The RIFF size is not known until the chunks are in: it is patched in.
    let mut out = Vec::with_capacity(end);
    out.extend(b"RIFF\0\0\0\0WEBP");
    let mut at = 12;
    let mut removed_flags = 0u8;
    let mut saw_image = false;
    while at < end {
        let head = take(data, at, 8)?;
        let kind: [u8; 4] = head[..4].try_into().map_err(|_| "truncated")?;
        let len = usize::try_from(u32::from_le_bytes(
            head[4..8].try_into().map_err(|_| "truncated")?,
        ))
        .map_err(|_| "too long")?;
        let padded = len + (len & 1);
        let whole = take(data, at, 8 + padded)?;
        if at + 8 + padded > end {
            return Err("chunk beyond the RIFF size");
        }
        let payload = &whole[8..8 + len];
        match &kind {
            b"EXIF" => {
                if keep {
                    let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
                    let prefix = &payload[..payload.len() - tiff.len()];
                    match tiff_without_gps(tiff) {
                        Some(clean) => {
                            let mut p = prefix.to_vec();
                            p.extend(clean);
                            out.extend(riff_chunk(&kind, &p));
                        }
                        None => return Err("unreadable EXIF"),
                    }
                } else {
                    removed_flags |= 0x08;
                }
            }
            b"XMP " => removed_flags |= 0x04,
            b"VP8X" => {
                if len < 10 || at != 12 {
                    return Err("bad VP8X chunk");
                }
                out.extend(whole);
            }
            _ => {
                if matches!(&kind, b"VP8 " | b"VP8L" | b"ANMF") {
                    saw_image = true;
                }
                out.extend(whole);
            }
        }
        at += 8 + padded;
    }
    if !saw_image {
        return Err("no image data");
    }
    if removed_flags != 0 && out.get(12..16) == Some(b"VP8X") {
        out[20] &= !removed_flags;
    }
    let size = u32::try_from(out.len() - 8).map_err(|_| "too long")?;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

fn riff_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
    out
}

// =============================================================================
// GIF
// =============================================================================

fn gif(data: &[u8], policy: MetadataPolicy) -> Parsed<Vec<u8>> {
    let keep_comments = policy == MetadataPolicy::KeepWithoutLocation;
    let head = take(data, 0, 6)?;
    if head != b"GIF87a" && head != b"GIF89a" {
        return Err("not a GIF");
    }
    let flags = *take(data, 10, 1)?.first().ok_or("truncated")?;
    let table = if flags & 0x80 != 0 {
        3usize << ((flags & 7) + 1)
    } else {
        0
    };
    let mut at = 13 + table;
    take(data, 0, at)?;
    let mut out = data[..at].to_vec();
    loop {
        let introducer = *data.get(at).ok_or("truncated")?;
        match introducer {
            0x3B => {
                out.push(0x3B);
                break;
            }
            0x2C => {
                // Image descriptor, optional local table, LZW size, sub-blocks.
                let descriptor = take(data, at, 10)?;
                let local = descriptor[9];
                let local_table = if local & 0x80 != 0 {
                    3usize << ((local & 7) + 1)
                } else {
                    0
                };
                let start = at;
                at += 10 + local_table + 1;
                take(data, start, at - start)?;
                at = skip_sub_blocks(data, at)?;
                out.extend(&data[start..at]);
            }
            0x21 => {
                let label = *data.get(at + 1).ok_or("truncated")?;
                let start = at;
                let block_at = at + 2;
                let mut keep = true;
                match label {
                    0xFE => keep = keep_comments,
                    0xFF => {
                        let size = usize::from(*data.get(block_at).ok_or("truncated")?);
                        let id = take(data, block_at + 1, size)?;
                        keep = id == b"NETSCAPE2.0";
                    }
                    _ => {}
                }
                // The sub-blocks: for an application extension the first is the
                // identifier, itself a sub-block.
                at = skip_sub_blocks(data, block_at)?;
                if keep {
                    out.extend(&data[start..at]);
                }
            }
            _ => return Err("unknown GIF block"),
        }
    }
    // Bytes after the trailer are not part of the image and are not kept.
    Ok(out)
}

/// The offset after the sub-blocks starting at `at`, through the terminator.
fn skip_sub_blocks(data: &[u8], mut at: usize) -> Parsed<usize> {
    loop {
        let size = usize::from(*data.get(at).ok_or("truncated")?);
        at += 1 + size;
        if size == 0 {
            take(data, 0, at)?;
            return Ok(at);
        }
        take(data, 0, at)?;
    }
}
