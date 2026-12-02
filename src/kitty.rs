use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{Hide, Show},
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture},
    execute,
    terminal::{self, DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen},
};
use flate2::{Compression, write::ZlibEncoder};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::typeset::Geometry;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Screen {
    columns: u16,
    rows: u16,
    pixel_width: u32,
    pixel_height: u32,
    render_scale: u32,
}

impl Screen {
    pub(crate) fn measure() -> io::Result<Self> {
        let measured = terminal::window_size().ok();
        let (columns, rows) = match measured.as_ref() {
            Some(size) if size.columns > 0 && size.rows > 0 => (size.columns, size.rows),
            None | Some(_) => terminal::size()?,
        };
        let pixel_width = measured.as_ref().filter(|size| size.width > 0).map_or_else(
            || u32::from(columns).saturating_mul(9),
            |size| u32::from(size.width),
        );
        let pixel_height = measured.filter(|size| size.height > 0).map_or_else(
            || u32::from(rows).saturating_mul(18),
            |size| u32::from(size.height),
        );
        let logical_pixels = pixel_height < u32::from(rows).saturating_mul(28);
        Ok(Self {
            columns: columns.max(1),
            rows: rows.max(1),
            pixel_width,
            pixel_height,
            render_scale: if logical_pixels { 2 } else { 1 },
        })
    }

    pub(crate) const fn columns(self) -> u16 {
        self.columns
    }

    pub(crate) const fn rows(self) -> u16 {
        self.rows
    }

    pub(crate) fn page_rows(self) -> u16 {
        self.rows.saturating_sub(2).max(1)
    }

    pub(crate) fn geometry(self) -> Geometry {
        let height = self
            .pixel_height
            .saturating_mul(u32::from(self.page_rows()))
            .checked_div(u32::from(self.rows))
            .unwrap_or(1);
        Geometry {
            width: self
                .pixel_width
                .saturating_mul(self.render_scale)
                .clamp(1, 8192),
            height: height.saturating_mul(self.render_scale).clamp(1, 8192),
            scale: 2.0,
        }
    }

    pub(crate) fn cover_cells(self, columns: u16, rows: u16) -> (u16, u16) {
        let cell_width = self
            .pixel_width
            .checked_div(u32::from(self.columns))
            .unwrap_or(9)
            .max(1);
        let cell_height = self
            .pixel_height
            .checked_div(u32::from(self.rows))
            .unwrap_or(18)
            .max(1);
        let width = u32::from(columns.min(32)).saturating_mul(cell_width).min(
            u32::from(rows)
                .saturating_mul(cell_height)
                .saturating_mul(2)
                .checked_div(3)
                .unwrap_or_default(),
        );
        let height = width.saturating_mul(3).checked_div(2).unwrap_or_default();
        (
            u16::try_from(width.checked_div(cell_width).unwrap_or_default())
                .unwrap_or(1)
                .max(1),
            u16::try_from(height.checked_div(cell_height).unwrap_or_default())
                .unwrap_or(1)
                .max(1),
        )
    }

    pub(crate) fn pointer(self, column: u16, row: u16) -> (f32, f32) {
        use crate::typeset::pixels;
        let geometry = self.geometry();
        (
            (f32::from(column) + 0.5) * pixels(geometry.width) / f32::from(self.columns),
            (f32::from(row) + 0.5) * pixels(geometry.height) / f32::from(self.page_rows()),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) column: u16,
    pub(crate) row: u16,
    pub(crate) columns: u16,
    pub(crate) rows: u16,
}

pub(crate) struct Bitmap {
    encoded: String,
    size: (u32, u32),
}

impl Bitmap {
    pub(crate) fn encode(pixels: &[u8], size: (u32, u32)) -> io::Result<Self> {
        let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressed.write_all(pixels)?;
        Ok(Self {
            encoded: STANDARD.encode(compressed.finish()?),
            size,
        })
    }
}

pub(crate) struct Terminal {
    out: io::BufWriter<io::Stdout>,
    image: Option<u8>,
    footer: Option<(Screen, [String; 2])>,
    text: Option<(Screen, Vec<String>)>,
    cover: Option<(u64, Placement)>,
}

impl Terminal {
    pub(crate) fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut term = Self {
            out: io::BufWriter::new(io::stdout()),
            image: None,
            footer: None,
            text: None,
            cover: None,
        };
        execute!(
            term.out,
            EnterAlternateScreen,
            DisableLineWrap,
            Hide,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(term)
    }

    fn synchronized(&mut self, frame: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        self.out.write_all(b"\x1b[?2026h")?;
        let result = frame(self);
        let finish = self
            .out
            .write_all(b"\x1b[?2026l")
            .and_then(|()| self.out.flush());
        result.and(finish)
    }

    fn delete(&mut self, id: u8) -> io::Result<()> {
        write!(self.out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
    }

    fn line(&mut self, row: u16, columns: u16, text: &str) -> io::Result<()> {
        write!(
            self.out,
            "\x1b[{};1H\x1b[2K",
            u32::from(row).saturating_add(1)
        )?;
        let mut remaining = usize::from(columns);
        for cluster in text
            .graphemes(true)
            .filter(|cluster| !cluster.chars().any(char::is_control))
        {
            let width = cluster.width();
            if width > remaining {
                break;
            }
            self.out.write_all(cluster.as_bytes())?;
            remaining = remaining.saturating_sub(width);
        }
        Ok(())
    }

    pub(crate) fn page(
        &mut self,
        screen: Screen,
        pixels: &[u8],
        size: (u32, u32),
        footer: [&str; 2],
    ) -> io::Result<()> {
        let encoded = Bitmap::encode(pixels, size)?;
        self.synchronized(|term| {
            if term.text.take().is_some() {
                for row in 0..screen.page_rows() {
                    term.line(row, screen.columns, "")?;
                }
            }
            term.place(
                &encoded,
                Placement {
                    column: 0,
                    row: 0,
                    columns: screen.columns,
                    rows: screen.page_rows(),
                },
            )?;
            term.cover = None;
            if term.footer.as_ref().is_none_or(|&(previous, ref lines)| {
                previous != screen || lines.each_ref().map(String::as_str) != footer
            }) {
                for (row, text) in (screen.page_rows()..screen.rows).zip(footer) {
                    term.line(row, screen.columns, text)?;
                }
                term.footer = Some((screen, footer.map(str::to_owned)));
            }
            Ok(())
        })
    }

    fn place(&mut self, bitmap: &Bitmap, placement: Placement) -> io::Result<()> {
        let id = if self.image == Some(1) { 2 } else { 1 };
        let chunks = bitmap.encoded.as_bytes().chunks(4096);
        let count = chunks.len();
        let (width, height) = bitmap.size;
        for (index, chunk) in chunks.enumerate() {
            let more = u8::from(index.saturating_add(1) < count);
            if index == 0 {
                write!(
                    self.out,
                    "\x1b_Ga=t,t=d,f=32,o=z,s={width},v={height},i={id},q=2,m={more};"
                )?;
            } else {
                write!(self.out, "\x1b_Gm={more};")?;
            }
            self.out.write_all(chunk)?;
            self.out.write_all(b"\x1b\\")?;
        }
        write!(
            self.out,
            "\x1b[{};{}H\x1b_Ga=p,i={id},q=2,C=1,c={},r={}\x1b\\",
            u32::from(placement.row).saturating_add(1),
            u32::from(placement.column).saturating_add(1),
            placement.columns,
            placement.rows
        )?;
        if let Some(previous) = self.image.replace(id) {
            self.delete(previous)?;
        }
        Ok(())
    }

    pub(crate) fn home_view(
        &mut self,
        screen: Screen,
        rows: &[String],
        cover: Option<(&Bitmap, Placement, u64)>,
    ) -> io::Result<()> {
        self.footer = None;
        self.synchronized(|term| {
            term.text_frame(screen, rows)?;
            if let Some((bitmap, placement, serial)) = cover {
                if term.cover != Some((serial, placement)) {
                    term.place(bitmap, placement)?;
                    term.cover = Some((serial, placement));
                }
            } else {
                term.cover = None;
                if let Some(id) = term.image.take() {
                    term.delete(id)?;
                }
            }
            Ok(())
        })
    }

    fn text_frame(&mut self, screen: Screen, rows: &[String]) -> io::Result<()> {
        let previous = self.text.take();
        let comparable = previous.as_ref().filter(|frame| frame.0 == screen);
        for row in 0..screen.rows {
            let index = usize::from(row);
            let line = rows.get(index).map_or("", String::as_str);
            if comparable.is_none_or(|frame| frame.1.get(index).map_or("", String::as_str) != line)
            {
                self.line(row, screen.columns, line)?;
            }
        }
        let mut lines = previous.map_or_else(Vec::new, |(_, lines)| lines);
        rows.clone_into(&mut lines);
        self.text = Some((screen, lines));
        Ok(())
    }

    pub(crate) fn menu(&mut self, screen: Screen, rows: &[String]) -> io::Result<()> {
        self.home_view(screen, rows, None)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(id) = self.image {
            drop(self.delete(id));
        }
        drop(execute!(
            self.out,
            DisableBracketedPaste,
            DisableMouseCapture,
            Show,
            EnableLineWrap,
            LeaveAlternateScreen
        ));
        drop(terminal::disable_raw_mode());
    }
}
