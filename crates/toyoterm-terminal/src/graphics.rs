//! Bounded terminal graphics. File I/O is delegated to immutable host-worker jobs.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};

mod file;
pub(crate) mod handler;
pub use file::{ImageFileRequest, ImageFileResult};
mod sixel;
pub(crate) mod stream;

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_STORED_BYTES: usize = 64 * 1024 * 1024;
const MAX_IMAGES: usize = 128;
const MAX_TEXT_BLOCKS: usize = 4_096;
const MAX_SIDE: u32 = 4096;

#[cfg(test)]
mod soak_tests {
    use super::*;

    #[test]
    #[ignore = "opt-in short soak: scripts/soak-test.py"]
    fn soak_placement_byte_budget() {
        let pixels = Pixels {
            width: 2048,
            height: 2048,
            rgba: Arc::from(vec![255; 2048 * 2048 * 4]),
        };
        let mut graphics = Graphics::new();
        for iteration in 1..=1_000 {
            graphics.place(
                pixels.clone(),
                (0, 0),
                (1, 1),
                PlacementIdentity {
                    ids: (0, 0),
                    kind: PlacementKind::Sixel,
                },
                false,
                (2048, 2048),
            );
            let bytes = graphics
                .placements
                .iter()
                .map(|p| p.image.rgba.len())
                .sum::<usize>();
            assert!(bytes <= MAX_STORED_BYTES);
            assert!(graphics.placements.len() <= 4);
            if iteration % 100 == 0 {
                println!(
                    "soak placement iteration={iteration} bytes={bytes} placements={}",
                    graphics.placements.len()
                );
            }
        }
        graphics.reset();
        assert_eq!(graphics.resource_counts(), (0, 0, 0));
        assert_eq!(Arc::strong_count(&pixels.rgba), 1);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalImage {
    /// Unique revision, independent of the client-supplied Kitty image ID.
    pub id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub column: u16,
    /// May be negative when an image is partially above the viewport.
    pub row: i32,
    pub display_width: u32,
    pub display_height: u32,
    pub columns: u16,
    pub rows: u16,
}

struct Placement {
    image: TerminalImage,
    kitty_id: u32,
    placement_id: u32,
    alternate: bool,
    kind: PlacementKind,
}

pub(crate) struct TextBlock {
    pub text: String,
    pub column: u16,
    pub row: i32,
    pub columns: u8,
    pub size: crate::TextSize,
    alternate: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum TextBlockCell<'a> {
    Empty,
    Covered,
    Anchor(&'a TextBlock),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlacementKind {
    Sixel,
    Kitty,
    Iterm,
}

#[derive(Clone, Copy)]
struct PlacementIdentity {
    ids: (u32, u32),
    kind: PlacementKind,
}

#[derive(Clone, Copy)]
struct VirtualPlacement {
    image_id: u32,
    placement_id: u32,
    columns: u16,
    rows: u16,
    revision: u64,
}

pub(crate) struct PlaceholderCell {
    pub column: u16,
    pub row: i32,
    pub image_color: u32,
    pub placement_color: u32,
    pub diacritics: [u16; 3],
    pub diacritic_count: u8,
}

#[derive(Clone, Debug)]
pub(crate) struct Pixels {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

struct ItermTransfer {
    header: Vec<u8>,
    data: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct Graphics {
    placements: Vec<Placement>,
    text_blocks: Vec<TextBlock>,
    stored: BTreeMap<u32, Pixels>,
    virtual_placements: Vec<VirtualPlacement>,
    kitty_transfer: Option<(BTreeMap<String, String>, Vec<u8>)>,
    iterm_transfer: Option<ItermTransfer>,
    serial: u64,
    pub region: Option<(i32, i32)>,
    pub cell_size: (u16, u16),
}

pub(crate) struct GraphicResult {
    pub file: Option<ImageFileRequest>,
    pub advance: Option<(u16, u16)>,
    pub reply: Option<String>,
    pub download: Option<FileDownload>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileDownload {
    pub name: Option<String>,
    pub data: Vec<u8>,
}

enum ItermContent {
    Image(Pixels, Option<(u32, u32)>),
    Download(FileDownload),
}

impl Graphics {
    #[cfg(test)]
    pub(crate) fn resource_counts(&self) -> (usize, usize, usize) {
        (
            self.stored.len(),
            self.placements.len(),
            self.stored.values().map(|pixels| pixels.rgba.len()).sum(),
        )
    }
    pub(crate) fn trace_resources(&self) {
        tracing::trace!(
            target: "toyoterm::soak",
            image_count = self.stored.len(),
            image_bytes = self.stored.values().map(|pixels| pixels.rgba.len()).sum::<usize>(),
            placements = self.placements.len(),
            placement_bytes = self.placements.iter().map(|p| p.image.rgba.len()).sum::<usize>(),
            virtual_placements = self.virtual_placements.len(),
            "terminal graphics resources (placement bytes may share pixels)"
        );
    }
    pub fn has_placements(&self) -> bool {
        !self.placements.is_empty() || !self.text_blocks.is_empty()
    }
    pub fn new() -> Self {
        Self {
            cell_size: (8, 16),
            ..Self::default()
        }
    }
    pub fn snapshot(
        &self,
        alternate: bool,
        offset: i32,
        rows: u16,
        placeholders: &[PlaceholderCell],
    ) -> Vec<TerminalImage> {
        let mut images = self
            .placements
            .iter()
            .filter_map(|p| {
                let mut image = p.image.clone();
                image.row += offset;
                (p.alternate == alternate
                    && image.row < i32::from(rows)
                    && image.row + i32::from(image.rows) > 0)
                    .then_some(image)
            })
            .collect::<Vec<_>>();
        images.extend(self.placeholder_images(placeholders, rows));
        images
    }

    pub fn reset(&mut self) {
        self.placements.clear();
        self.text_blocks.clear();
        self.stored.clear();
        self.virtual_placements.clear();
        self.kitty_transfer = None;
        self.iterm_transfer = None;
        self.region = None;
    }

    fn placeholder_images(
        &self,
        placeholders: &[PlaceholderCell],
        screen_rows: u16,
    ) -> Vec<TerminalImage> {
        let mut previous: Option<(u16, i32, u32, u32, u16, u16, u8)> = None;
        let mut high_bytes = BTreeMap::<(u32, u32), u8>::new();
        let mut seen = BTreeSet::new();
        let mut images = Vec::new();

        for cell in placeholders {
            let colors = (cell.image_color, cell.placement_color);
            let adjacent = previous.filter(|previous| {
                previous.0.checked_add(1) == Some(cell.column)
                    && previous.1 == cell.row
                    && (previous.2, previous.3) == colors
            });
            let decoded = match &cell.diacritics[..usize::from(cell.diacritic_count)] {
                [] => {
                    adjacent.map(|previous| (previous.4, previous.5.saturating_add(1), previous.6))
                }
                [row] => {
                    let row = *row;
                    let column = adjacent
                        .filter(|previous| previous.4 == row)
                        .map_or(0, |previous| previous.5.saturating_add(1));
                    Some((row, column, *high_bytes.get(&colors).unwrap_or(&0)))
                }
                [row, column] => Some((
                    *row,
                    *column,
                    adjacent
                        .filter(|previous| previous.4 == *row && previous.5 + 1 == *column)
                        .map_or(*high_bytes.get(&colors).unwrap_or(&0), |previous| {
                            previous.6
                        }),
                )),
                [row, column, high, ..] if *high <= u16::from(u8::MAX) => {
                    Some((*row, *column, *high as u8))
                }
                _ => None,
            };
            let Some((image_row, image_column, high)) = decoded else {
                previous = None;
                continue;
            };
            high_bytes.insert(colors, high);
            previous = Some((
                cell.column,
                cell.row,
                cell.image_color,
                cell.placement_color,
                image_row,
                image_column,
                high,
            ));

            let image_id = (u32::from(high) << 24) | cell.image_color;
            let Some(virtual_placement) = self.virtual_placements.iter().rev().find(|placement| {
                placement.image_id == image_id
                    && (cell.placement_color == 0 || placement.placement_id == cell.placement_color)
            }) else {
                continue;
            };
            let origin_column = i32::from(cell.column) - i32::from(image_column);
            let origin_row = cell.row - i32::from(image_row);
            if origin_column < 0
                || origin_column > i32::from(u16::MAX)
                || origin_row >= i32::from(screen_rows)
                || origin_row + i32::from(virtual_placement.rows) <= 0
                || !seen.insert((
                    image_id,
                    virtual_placement.placement_id,
                    origin_column,
                    origin_row,
                ))
            {
                continue;
            }
            let Some(pixels) = self.stored.get(&image_id) else {
                continue;
            };
            images.push(TerminalImage {
                id: virtual_placement.revision,
                width: pixels.width,
                height: pixels.height,
                rgba: pixels.rgba.clone(),
                column: origin_column as u16,
                row: origin_row,
                display_width: u32::from(virtual_placement.columns) * self.size().0,
                display_height: u32::from(virtual_placement.rows) * self.size().1,
                columns: virtual_placement.columns,
                rows: virtual_placement.rows,
            });
        }
        images
    }

    pub fn cancel_transfer(&mut self) {
        self.kitty_transfer = None;
        self.iterm_transfer = None;
    }

    pub fn clear(&mut self, alternate: bool, start: i32, end: i32) {
        self.clear_images(alternate, start, end);
        self.text_blocks.retain(|block| {
            block.alternate != alternate
                || block.row >= end
                || block.row + i32::from(block.size.rows) <= start
        });
    }

    pub fn clear_images(&mut self, alternate: bool, start: i32, end: i32) {
        self.placements.retain(|p| {
            p.alternate != alternate
                || p.image.row >= end
                || p.image.row + i32::from(p.image.rows) <= start
        });
    }

    pub fn clear_columns(&mut self, alternate: bool, row: i32, start: u16, end: u16) {
        self.clear_image_columns(alternate, row, start, end);
        self.text_blocks.retain(|block| {
            block.alternate != alternate
                || row < block.row
                || row >= block.row + i32::from(block.size.rows)
                || end <= block.column
                || start >= block.column.saturating_add(u16::from(block.columns))
        });
    }

    pub fn clear_image_columns(&mut self, alternate: bool, row: i32, start: u16, end: u16) {
        self.placements.retain(|placement| {
            placement.alternate != alternate
                || row < placement.image.row
                || row >= placement.image.row + i32::from(placement.image.rows)
                || end <= placement.image.column
                || start
                    >= placement
                        .image
                        .column
                        .saturating_add(placement.image.columns)
        });
    }

    pub fn overwrite(&mut self, alternate: bool, row: i32, start: u16, end: u16) {
        self.placements.retain(|placement| {
            placement.kind == PlacementKind::Kitty
                || placement.alternate != alternate
                || row < placement.image.row
                || row >= placement.image.row + i32::from(placement.image.rows)
                || end <= placement.image.column
                || start
                    >= placement
                        .image
                        .column
                        .saturating_add(placement.image.columns)
        });
        self.text_blocks.retain(|block| {
            block.alternate != alternate
                || row < block.row
                || row >= block.row + i32::from(block.size.rows)
                || end <= block.column
                || start >= block.column.saturating_add(u16::from(block.columns))
        });
    }

    pub fn scroll(&mut self, alternate: bool, top: i32, bottom: i32, amount: i32, history: usize) {
        self.placements.retain_mut(|p| {
            if p.alternate == alternate
                && p.image.row < bottom
                && (p.image.row >= top || (top == 0 && amount > 0))
            {
                p.image.row -= amount;
                let minimum = if top == 0 && !alternate {
                    -(history as i32)
                } else {
                    top
                };
                return p.image.row + i32::from(p.image.rows) > minimum && p.image.row < bottom;
            }
            true
        });
        self.text_blocks.retain_mut(|block| {
            if block.alternate == alternate
                && block.row < bottom
                && (block.row >= top || (top == 0 && amount > 0))
            {
                block.row -= amount;
                let minimum = if top == 0 && !alternate {
                    -(history as i32)
                } else {
                    top
                };
                return block.row + i32::from(block.size.rows) > minimum && block.row < bottom;
            }
            true
        });
    }

    pub fn add_text_block(
        &mut self,
        text: String,
        column: u16,
        row: i32,
        columns: u8,
        size: crate::TextSize,
        alternate: bool,
    ) {
        self.text_blocks.push(TextBlock {
            text,
            column,
            row,
            columns,
            size,
            alternate,
        });
        if self.text_blocks.len() > MAX_TEXT_BLOCKS {
            self.text_blocks.remove(0);
        }
    }

    /// Fill a reusable row buffer and return the visible end of this row's anchors.
    pub fn snapshot_text_blocks<'a>(
        &'a self,
        alternate: bool,
        row: i32,
        columns: u16,
        cells: &mut Vec<TextBlockCell<'a>>,
    ) -> u16 {
        cells.clear();
        let mut anchor_end = 0;
        for block in &self.text_blocks {
            if block.alternate != alternate
                || row < block.row
                || row >= block.row + i32::from(block.size.rows)
                || block.column >= columns
            {
                continue;
            }

            let end = block
                .column
                .saturating_add(u16::from(block.columns))
                .min(columns);
            let start = usize::from(block.column);
            let end_index = usize::from(end);
            if end_index > cells.len() {
                cells.resize(end_index, TextBlockCell::Empty);
            }
            for cell in &mut cells[start..end_index] {
                if matches!(cell, TextBlockCell::Empty) {
                    *cell = TextBlockCell::Covered;
                }
            }
            if row == block.row {
                // An anchor takes precedence over coverage from any other block.
                cells[start] = TextBlockCell::Anchor(block);
                anchor_end = anchor_end.max(end);
            }
        }
        anchor_end
    }

    pub fn text_block_bounds_at(
        &self,
        alternate: bool,
        row: i32,
        column: u16,
    ) -> Option<(i32, u16, u16)> {
        self.text_block_covering(alternate, row, column)
            .map(|block| {
                (
                    block.row,
                    block.column,
                    block.column.saturating_add(u16::from(block.columns)),
                )
            })
    }

    pub fn text_block_covering(
        &self,
        alternate: bool,
        row: i32,
        column: u16,
    ) -> Option<&TextBlock> {
        self.text_blocks.iter().rev().find(|block| {
            block.alternate == alternate
                && row >= block.row
                && row < block.row + i32::from(block.size.rows)
                && column >= block.column
                && column < block.column.saturating_add(u16::from(block.columns))
        })
    }

    pub fn append_to_text_block(
        &mut self,
        alternate: bool,
        row: i32,
        column: u16,
        character: char,
    ) -> bool {
        let Some(block) = self.text_blocks.iter_mut().rev().find(|block| {
            block.alternate == alternate
                && row >= block.row
                && row < block.row + i32::from(block.size.rows)
                && column >= block.column
                && column < block.column.saturating_add(u16::from(block.columns))
        }) else {
            return false;
        };
        block.text.push(character);
        true
    }

    pub fn insert_text_columns(
        &mut self,
        alternate: bool,
        row: i32,
        at: u16,
        count: u16,
        limit: u16,
    ) {
        self.text_blocks.retain_mut(|block| {
            if block.alternate != alternate
                || row < block.row
                || row >= block.row + i32::from(block.size.rows)
            {
                return true;
            }
            let end = block.column.saturating_add(u16::from(block.columns));
            if block.size.rows > 1 && end > at || block.column < at && end > at {
                return false;
            }
            if block.column >= at {
                block.column = block.column.saturating_add(count);
                return block.column.saturating_add(u16::from(block.columns)) <= limit;
            }
            true
        });
    }

    pub fn delete_text_columns(&mut self, alternate: bool, row: i32, at: u16, count: u16) {
        let deleted_end = at.saturating_add(count);
        self.text_blocks.retain_mut(|block| {
            if block.alternate != alternate
                || row < block.row
                || row >= block.row + i32::from(block.size.rows)
            {
                return true;
            }
            let end = block.column.saturating_add(u16::from(block.columns));
            if block.size.rows > 1 && end > at || block.column < deleted_end && end > at {
                return false;
            }
            if block.column >= deleted_end {
                block.column -= count.min(block.column);
            }
            true
        });
    }

    pub fn prepare_insert_text_lines(&mut self, alternate: bool, at: i32, count: i32, bottom: i32) {
        self.text_blocks.retain(|block| {
            if block.alternate != alternate {
                return true;
            }
            let end = block.row + i32::from(block.size.rows);
            let split_at_insertion = block.row < at && end > at;
            let clipped_after_shift = block.row >= at && end.saturating_add(count) > bottom;
            !split_at_insertion && !clipped_after_shift
        });
    }

    pub fn prepare_delete_text_lines(&mut self, alternate: bool, at: i32, count: i32) {
        let deleted_end = at.saturating_add(count);
        self.text_blocks.retain(|block| {
            let end = block.row + i32::from(block.size.rows);
            block.alternate != alternate || end <= at || block.row >= deleted_end
        });
    }

    pub(super) fn size(&self) -> (u32, u32) {
        (
            u32::from(self.cell_size.0.max(1)),
            u32::from(self.cell_size.1.max(1)),
        )
    }

    fn place(
        &mut self,
        pixels: Pixels,
        at: (u16, i32),
        cells: (u16, u16),
        identity: PlacementIdentity,
        alternate: bool,
        display: (u32, u32),
    ) {
        let ids = identity.ids;
        if ids.0 != 0 && ids.1 != 0 {
            self.placements
                .retain(|p| p.kitty_id != ids.0 || p.placement_id != ids.1);
        }
        self.serial = self.serial.wrapping_add(1);
        self.placements.push(Placement {
            image: TerminalImage {
                id: self.serial,
                width: pixels.width,
                height: pixels.height,
                rgba: pixels.rgba,
                column: at.0,
                row: at.1,
                columns: cells.0,
                rows: cells.1,
                display_width: display.0,
                display_height: display.1,
            },
            kitty_id: ids.0,
            placement_id: ids.1,
            alternate,
            kind: identity.kind,
        });
        // Count shared pixels conservatively; eviction is deterministic and bounded.
        while self.placements.len() > MAX_IMAGES
            || self
                .placements
                .iter()
                .map(|p| p.image.rgba.len())
                .sum::<usize>()
                > MAX_STORED_BYTES
        {
            self.placements.remove(0);
        }
    }

    pub fn receive(
        &mut self,
        kind: u8,
        payload: &[u8],
        at: (u16, i32),
        screen: (u16, u16),
        alternate: bool,
        terminal_background: [u8; 4],
    ) -> GraphicResult {
        let _decode = crate::performance::Stage::new("image_decode_place");
        let mut result = GraphicResult {
            advance: None,
            reply: None,
            download: None,
            file: None,
        };
        if kind == b'_' {
            return self.kitty(payload, at, screen, alternate, None);
        }
        let decoded = if kind == b'P' {
            sixel::decode(payload, terminal_background).map(|p| ItermContent::Image(p, None))
        } else {
            self.iterm(payload, screen)
        };
        if let Some(ItermContent::Download(download)) = decoded {
            result.download = Some(download);
        } else if let Some(ItermContent::Image(pixels, requested)) = decoded {
            let cell = self.size();
            let display = requested.unwrap_or((pixels.width, pixels.height));
            let cells = (
                display.0.div_ceil(cell.0).min(u32::from(u16::MAX)) as u16,
                display.1.div_ceil(cell.1).min(u32::from(u16::MAX)) as u16,
            );
            let kind = if kind == b'P' {
                PlacementKind::Sixel
            } else {
                PlacementKind::Iterm
            };
            self.place(
                pixels,
                at,
                cells,
                PlacementIdentity { ids: (0, 0), kind },
                alternate,
                display,
            );
            result.advance = Some(cells);
        }
        result
    }

    fn iterm(&mut self, payload: &[u8], screen: (u16, u16)) -> Option<ItermContent> {
        if let Some(payload) = payload.strip_prefix(b"1337;File=") {
            self.iterm_transfer = None;
            let (header, data) = payload.split_once_byte(b':');
            return iterm_file(header, data, self.size(), screen);
        }

        if let Some(header) = payload.strip_prefix(b"1337;MultipartFile=") {
            self.iterm_transfer = None;
            let keys = iterm_keys(header)?;
            if matches!(value(&keys, "inline", "0"), "0" | "1") && header.len() <= MAX_BYTES {
                self.iterm_transfer = Some(ItermTransfer {
                    header: header.to_vec(),
                    data: Vec::new(),
                });
            }
            return None;
        }

        if let Some(data) = payload.strip_prefix(b"1337;FilePart=") {
            let transfer = self.iterm_transfer.as_mut()?;
            if transfer
                .header
                .len()
                .saturating_add(transfer.data.len())
                .saturating_add(data.len())
                > MAX_BYTES
            {
                self.iterm_transfer = None;
                return None;
            }
            transfer.data.extend_from_slice(data);
            return None;
        }

        if payload == b"1337;FileEnd" {
            let transfer = self.iterm_transfer.take()?;
            return iterm_file(&transfer.header, &transfer.data, self.size(), screen);
        }

        None
    }

    pub fn complete_file(
        &mut self,
        payload: &[u8],
        at: (u16, i32),
        screen: (u16, u16),
        alternate: bool,
        result: ImageFileResult,
    ) -> GraphicResult {
        self.kitty(payload, at, screen, alternate, Some(result.pixels))
    }

    fn kitty(
        &mut self,
        payload: &[u8],
        at: (u16, i32),
        screen: (u16, u16),
        alternate: bool,
        file_pixels: Option<Result<Pixels, &'static str>>,
    ) -> GraphicResult {
        let mut result = GraphicResult {
            advance: None,
            reply: None,
            download: None,
            file: None,
        };
        let Some(payload) = payload.strip_prefix(b"G") else {
            return result;
        };
        let (header, data) = payload.split_once_byte(b';');
        let Ok(header) = std::str::from_utf8(header) else {
            return result;
        };
        let mut keys: BTreeMap<String, String> = header
            .split(',')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let mut data = data.to_vec();
        if let Some((previous, mut bytes)) = self.kitty_transfer.take() {
            let continuation =
                keys.contains_key("m") && keys.keys().all(|key| matches!(key.as_str(), "m" | "q"));
            if continuation {
                if bytes.len().saturating_add(data.len()) > MAX_BYTES {
                    return result;
                }
                bytes.extend_from_slice(&data);
                data = bytes;
                let more = keys.remove("m");
                let quiet = keys.remove("q");
                keys = previous;
                if let Some(more) = more {
                    keys.insert("m".into(), more);
                }
                if let Some(quiet) = quiet {
                    keys.insert("q".into(), quiet);
                }
            }
        }
        let action = value(&keys, "a", "t");
        if action != "d" && value(&keys, "t", "d") == "d" && value(&keys, "m", "0") == "1" {
            if data.len() <= MAX_BYTES {
                self.kitty_transfer = Some((keys, data));
            }
            return result;
        }
        let id = number(&keys, "i", 0);
        let placement = number(&keys, "p", 0);
        let quiet = number(&keys, "q", 0);
        let attempt = (|| -> Result<(), &'static str> {
            if value(&keys, "t", "d") == "f" && value(&keys, "m", "0") != "0" {
                return Err("EINVAL:file transmission cannot be chunked");
            }
            if action == "d" {
                let delete = value(&keys, "d", "a");
                let removed_ids = match delete {
                    "a" | "A" => {
                        let mut removed = Vec::new();
                        self.placements.retain(|p| {
                            let visible = p.alternate == alternate
                                && p.image.row < i32::from(screen.1)
                                && p.image.row + i32::from(p.image.rows) > 0;
                            if visible && p.kitty_id != 0 {
                                removed.push(p.kitty_id);
                            }
                            !visible
                        });
                        removed
                    }
                    "i" | "I" => {
                        self.placements.retain(|p| {
                            p.kitty_id != id || (placement != 0 && p.placement_id != placement)
                        });
                        self.virtual_placements.retain(|p| {
                            p.image_id != id || (placement != 0 && p.placement_id != placement)
                        });
                        vec![id]
                    }
                    _ => return Err("ENOTSUP:unsupported delete selector"),
                };
                if matches!(delete, "A" | "I") {
                    for removed_id in removed_ids {
                        if !self
                            .placements
                            .iter()
                            .any(|placement| placement.kitty_id == removed_id)
                            && !self
                                .virtual_placements
                                .iter()
                                .any(|placement| placement.image_id == removed_id)
                        {
                            self.stored.remove(&removed_id);
                        }
                    }
                }
                return Ok(());
            }
            if !matches!(action, "t" | "T" | "p" | "q") {
                return Err("ENOTSUP:unsupported action");
            }
            // Reject advanced placement semantics instead of silently displaying incorrectly.
            if ["P", "Q", "x", "y", "w", "h", "X", "Y", "z", "I"]
                .iter()
                .any(|k| number(&keys, k, 0) != 0)
            {
                return Err("ENOTSUP:unsupported placement");
            }
            let virtual_placement = number(&keys, "U", 0);
            if virtual_placement > 1 {
                return Err("EINVAL:invalid virtual placement");
            }
            let pixels = if action == "p" {
                self.stored
                    .get(&id)
                    .cloned()
                    .ok_or("ENOENT:unknown image")?
            } else {
                match value(&keys, "t", "d") {
                    "f" => {
                        if let Some(pixels) = file_pixels {
                            pixels?
                        } else {
                            result.file = Some(ImageFileRequest::new(&keys, &data)?);
                            return Ok(());
                        }
                    }
                    "d" => decode_pixels(
                        number(&keys, "f", 32),
                        number(&keys, "s", 0),
                        number(&keys, "v", 0),
                        value(&keys, "o", ""),
                        STANDARD
                            .decode(&data)
                            .map_err(|_| "EINVAL:invalid base64")?,
                    )?,
                    _ => return Err("ENOTSUP:unsupported transmission medium"),
                }
            };
            if action == "q" {
                return Ok(());
            }
            if action != "p" && id != 0 {
                let bytes: usize = self
                    .stored
                    .iter()
                    .filter(|(key, _)| **key != id)
                    .map(|(_, p)| p.rgba.len())
                    .sum();
                if bytes + pixels.rgba.len() > MAX_STORED_BYTES
                    || (self.stored.len() >= MAX_IMAGES && !self.stored.contains_key(&id))
                {
                    return Err("ENOSPC:image storage full");
                }
                // Image IDs are global. Re-transmission replaces the image data and
                // removes every old placement before an optional new placement.
                self.placements.retain(|placement| placement.kitty_id != id);
                self.virtual_placements
                    .retain(|placement| placement.image_id != id);
                self.stored.insert(id, pixels.clone());
            }
            if action == "t" {
                return Ok(());
            }
            let cell = self.size();
            let columns = number(&keys, "c", pixels.width.div_ceil(cell.0));
            let rows = number(&keys, "r", pixels.height.div_ceil(cell.1));
            if columns == 0
                || rows == 0
                || columns > u32::from(u16::MAX)
                || rows > u32::from(u16::MAX)
            {
                return Err("EINVAL:invalid placement size");
            }
            if virtual_placement == 1 {
                if id == 0 {
                    return Err("EINVAL:virtual placement requires image id");
                }
                self.serial = self.serial.wrapping_add(1);
                self.virtual_placements.retain(|existing| {
                    existing.image_id != id
                        || (placement != 0 && existing.placement_id != placement)
                });
                self.virtual_placements.push(VirtualPlacement {
                    image_id: id,
                    placement_id: placement,
                    columns: columns as u16,
                    rows: rows as u16,
                    revision: self.serial,
                });
                if self.virtual_placements.len() > MAX_IMAGES {
                    self.virtual_placements.remove(0);
                }
                return Ok(());
            }
            let display = match (keys.contains_key("c"), keys.contains_key("r")) {
                (false, false) => (pixels.width, pixels.height),
                (true, false) => (
                    columns * cell.0,
                    ((u64::from(pixels.height) * u64::from(columns) * u64::from(cell.0))
                        / u64::from(pixels.width))
                    .min(u64::from(u32::MAX)) as u32,
                ),
                (false, true) => (
                    ((u64::from(pixels.width) * u64::from(rows) * u64::from(cell.1))
                        / u64::from(pixels.height))
                    .min(u64::from(u32::MAX)) as u32,
                    rows * cell.1,
                ),
                (true, true) => (columns * cell.0, rows * cell.1),
            };
            let display = (display.0.max(1), display.1.max(1));
            let cells = (
                display.0.div_ceil(cell.0).min(u32::from(u16::MAX)) as u16,
                display.1.div_ceil(cell.1).min(u32::from(u16::MAX)) as u16,
            );
            self.place(
                pixels,
                at,
                cells,
                PlacementIdentity {
                    ids: (id, if id == 0 { 0 } else { placement }),
                    kind: PlacementKind::Kitty,
                },
                alternate,
                display,
            );
            if number(&keys, "C", 0) == 0 {
                result.advance = Some(cells);
            }
            Ok(())
        })();
        if result.file.is_none()
            && quiet < 2
            && (attempt.is_err() || quiet == 0)
            && (id != 0 || attempt.is_err())
        {
            let status = attempt.err().unwrap_or("OK");
            let placement = if placement == 0 {
                String::new()
            } else {
                format!(",p={placement}")
            };
            result.reply = Some(format!("\x1b_Gi={id}{placement};{status}\x1b\\"));
        }
        result
    }
}

fn decode_pixels(
    format: u32,
    width: u32,
    height: u32,
    compression: &str,
    mut bytes: Vec<u8>,
) -> Result<Pixels, &'static str> {
    match compression {
        "z" => {
            let mut inflated = Vec::new();
            flate2::read::ZlibDecoder::new(bytes.as_slice())
                .take(MAX_BYTES as u64 + 1)
                .read_to_end(&mut inflated)
                .map_err(|_| "EINVAL:invalid zlib data")?;
            if inflated.len() > MAX_BYTES {
                return Err("E2BIG:image too large");
            }
            bytes = inflated;
        }
        "" => {}
        _ => return Err("ENOTSUP:unsupported compression"),
    }
    match format {
        100 => decode_image(&bytes, true).ok_or("EINVAL:invalid PNG"),
        format @ (24 | 32) => {
            let length = pixel_length(width, height).ok_or("E2BIG:invalid dimensions")?;
            if bytes.len() != length / 4 * (format as usize / 8) {
                return Err("EINVAL:pixel length mismatch");
            }
            let rgba = if format == 24 {
                bytes
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 255])
                    .collect()
            } else {
                bytes
            };
            Ok(Pixels {
                width,
                height,
                rgba: Arc::from(rgba),
            })
        }
        _ => Err("ENOTSUP:unsupported format"),
    }
}

trait SplitByte {
    fn split_once_byte(&self, byte: u8) -> (&[u8], &[u8]);
}
impl SplitByte for [u8] {
    fn split_once_byte(&self, byte: u8) -> (&[u8], &[u8]) {
        self.iter()
            .position(|b| *b == byte)
            .map_or((self, &[]), |i| (&self[..i], &self[i + 1..]))
    }
}
fn value<'a>(keys: &'a BTreeMap<String, String>, key: &str, default: &'a str) -> &'a str {
    keys.get(key).map_or(default, String::as_str)
}
fn number(keys: &BTreeMap<String, String>, key: &str, default: u32) -> u32 {
    keys.get(key)
        .map_or(default, |v| v.parse().unwrap_or(u32::MAX))
}
fn pixel_length(width: u32, height: u32) -> Option<usize> {
    let length = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    (width > 0 && height > 0 && width <= MAX_SIDE && height <= MAX_SIDE && length <= MAX_BYTES)
        .then_some(length)
}
fn decode_image(bytes: &[u8], png_only: bool) -> Option<Pixels> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if png_only && reader.format() != Some(image::ImageFormat::Png) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_BYTES as u64);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    pixel_length(image.width(), image.height())?;
    Some(Pixels {
        width: image.width(),
        height: image.height(),
        rgba: Arc::from(image.into_rgba8().into_raw()),
    })
}

fn iterm_keys(header: &[u8]) -> Option<BTreeMap<String, String>> {
    let header = std::str::from_utf8(header).ok()?;
    Some(
        header
            .split(';')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
    )
}

fn iterm_file(
    header: &[u8],
    data: &[u8],
    cell: (u32, u32),
    screen: (u16, u16),
) -> Option<ItermContent> {
    let keys = iterm_keys(header)?;
    let bytes = STANDARD.decode(data).ok()?;
    if bytes.len() > MAX_BYTES {
        return None;
    }
    if keys.contains_key("size") && number(&keys, "size", 0) as usize != bytes.len() {
        return None;
    }
    if value(&keys, "inline", "0") == "0" {
        let name = match keys.get("name") {
            Some(encoded) => Some(String::from_utf8(STANDARD.decode(encoded).ok()?).ok()?),
            None => None,
        };
        return Some(ItermContent::Download(FileDownload { name, data: bytes }));
    }
    if value(&keys, "inline", "0") != "1" {
        return None;
    }
    let pixels = decode_image(&bytes, false)?;
    let dimension = |key, native: u32, cell: u32, screen: u16| -> Option<u32> {
        let val = value(&keys, key, "auto");
        if val == "auto" {
            Some(native)
        } else if let Some(px) = val.strip_suffix("px") {
            px.parse().ok()
        } else if let Some(percent) = val.strip_suffix('%') {
            Some(percent.parse::<u32>().ok()?.min(100) * u32::from(screen) * cell / 100)
        } else {
            val.parse::<u32>().ok()?.checked_mul(cell)
        }
    };
    let mut width = dimension("width", pixels.width, cell.0, screen.0)?;
    let mut height = dimension("height", pixels.height, cell.1, screen.1)?;
    if value(&keys, "preserveAspectRatio", "1") != "0" {
        let scale = match (
            value(&keys, "width", "auto") == "auto",
            value(&keys, "height", "auto") == "auto",
        ) {
            (false, true) => f64::from(width) / f64::from(pixels.width),
            (true, false) => f64::from(height) / f64::from(pixels.height),
            _ => (f64::from(width) / f64::from(pixels.width))
                .min(f64::from(height) / f64::from(pixels.height)),
        };
        if scale > 0.0 {
            width = ((f64::from(pixels.width) * scale) as u32).max(1);
            height = ((f64::from(pixels.height) * scale) as u32).max(1);
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some(ItermContent::Image(pixels, Some((width, height))))
}
