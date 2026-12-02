use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{Hide, Show},
    event::{DisableMouseCapture, EnableMouseCapture},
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

    pub(crate) fn pointer(self, column: u16, row: u16) -> (f32, f32) {
        use crate::typeset::pixels;
        let geometry = self.geometry();
        (
            (f32::from(column) + 0.5) * pixels(geometry.width) / f32::from(self.columns),
            (f32::from(row) + 0.5) * pixels(geometry.height) / f32::from(self.page_rows()),
        )
    }
}

pub(crate) struct Terminal {
    out: io::BufWriter<io::Stdout>,
    image: Option<u8>,
    footer: Option<(Screen, [String; 2])>,
    menu_visible: bool,
}

impl Terminal {
    pub(crate) fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut term = Self {
            out: io::BufWriter::new(io::stdout()),
            image: None,
            footer: None,
            menu_visible: false,
        };
        execute!(
            term.out,
            EnterAlternateScreen,
            DisableLineWrap,
            Hide,
            EnableMouseCapture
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
        let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
        compressed.write_all(pixels)?;
        let encoded = STANDARD.encode(compressed.finish()?);
        let id = if self.image == Some(1) { 2 } else { 1 };
        self.synchronized(|term| {
            if term.menu_visible {
                for row in 0..screen.page_rows() {
                    term.line(row, screen.columns, "")?;
                }
                term.menu_visible = false;
            }
            let chunks = encoded.as_bytes().chunks(4096);
            let count = chunks.len();
            for (index, chunk) in chunks.enumerate() {
                let more = u8::from(index.saturating_add(1) < count);
                if index == 0 {
                    write!(
                        term.out,
                        "\x1b_Ga=t,t=d,f=32,o=z,s={},v={},i={id},q=2,m={more};",
                        size.0, size.1
                    )?;
                } else {
                    write!(term.out, "\x1b_Gm={more};")?;
                }
                term.out.write_all(chunk)?;
                term.out.write_all(b"\x1b\\")?;
            }
            write!(
                term.out,
                "\x1b[1;1H\x1b_Ga=p,i={id},q=2,C=1,c={},r={}\x1b\\",
                screen.columns,
                screen.page_rows()
            )?;
            if let Some(previous) = term.image.replace(id) {
                term.delete(previous)?;
            }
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

    pub(crate) fn menu(&mut self, screen: Screen, rows: &[String]) -> io::Result<()> {
        self.footer = None;
        self.menu_visible = true;
        self.synchronized(|term| {
            if let Some(id) = term.image.take() {
                term.delete(id)?;
            }
            for row in 0..screen.rows {
                term.line(
                    row,
                    screen.columns,
                    rows.get(usize::from(row)).map_or("", String::as_str),
                )?;
            }
            Ok(())
        })
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(id) = self.image {
            drop(self.delete(id));
        }
        drop(execute!(
            self.out,
            DisableMouseCapture,
            Show,
            EnableLineWrap,
            LeaveAlternateScreen
        ));
        drop(terminal::disable_raw_mode());
    }
}
