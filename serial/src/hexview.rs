//! The Hex view's buffer: the raw byte stream (unframed), laid out as
//! hex-dump rows. A row holds one direction only, and a new row starts when
//! the direction changes, after a pause (`gap_ms`), or when it is full.
//! The chunks are kept too, so a change of layout rebuilds the rows.

use std::collections::VecDeque;

/// Bytes kept for the Hex view; the oldest go first.
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Rx,
    Tx,
}

#[derive(Clone)]
struct Chunk {
    t: f64,
    wall: String,
    dir: Dir,
    bytes: Vec<u8>,
}

pub struct Row {
    pub wall: String,
    pub dir: Dir,
    /// Offset of the row's first byte in its direction's stream.
    pub offset: u64,
    pub bytes: Vec<u8>,
    t_last: f64,
}

/// How rows are laid out.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    pub width: usize,
    /// Start a new row after this much silence; 0 never does.
    pub gap_ms: f64,
    pub show_tx: bool,
}

pub struct HexStream {
    chunks: VecDeque<Chunk>,
    kept: usize,
    pub rows: VecDeque<Row>,
    layout: Layout,
    offsets: [u64; 2],
    /// Bytes ever received / sent (not just those kept).
    pub total: [u64; 2],
}

impl HexStream {
    pub fn new(layout: Layout) -> Self {
        Self { chunks: VecDeque::new(), kept: 0, rows: VecDeque::new(), layout, offsets: [0; 2], total: [0; 2] }
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.layout);
    }

    pub fn push(&mut self, t: f64, wall: &str, dir: Dir, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total[dir as usize] += bytes.len() as u64;
        let chunk = Chunk { t, wall: wall.to_string(), dir, bytes: bytes.to_vec() };
        self.lay_out(&chunk);
        self.kept += bytes.len();
        self.chunks.push_back(chunk);
        while self.kept > MAX_BYTES {
            let Some(old) = self.chunks.pop_front() else { break };
            self.kept -= old.bytes.len();
            // Drop the rows that only held what is gone (approximately: by count).
            let mut drop = old.bytes.len();
            while drop > 0 {
                let Some(front) = self.rows.front() else { break };
                if front.bytes.len() > drop {
                    break;
                }
                drop -= front.bytes.len();
                self.rows.pop_front();
            }
        }
    }

    fn lay_out(&mut self, c: &Chunk) {
        if c.dir == Dir::Tx && !self.layout.show_tx {
            self.offsets[1] += c.bytes.len() as u64;
            return;
        }
        let width = self.layout.width.max(1);
        let gap = self.layout.gap_ms / 1000.0;
        let mut rest = c.bytes.as_slice();
        while !rest.is_empty() {
            let fits = self.rows.back().is_some_and(|r| {
                r.dir == c.dir && r.bytes.len() < width && !(gap > 0.0 && c.t - r.t_last >= gap)
            });
            if !fits {
                self.rows.push_back(Row {
                    wall: c.wall.clone(),
                    dir: c.dir,
                    offset: self.offsets[c.dir as usize],
                    bytes: Vec::with_capacity(width),
                    t_last: c.t,
                });
            }
            let row = self.rows.back_mut().unwrap();
            let n = (width - row.bytes.len()).min(rest.len());
            row.bytes.extend_from_slice(&rest[..n]);
            row.t_last = c.t;
            self.offsets[c.dir as usize] += n as u64;
            rest = &rest[n..];
        }
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Changes the layout and rebuilds the rows from the kept bytes.
    pub fn set_layout(&mut self, layout: Layout) {
        if layout == self.layout {
            return;
        }
        self.layout = layout;
        self.rows.clear();
        // Offsets restart from what is still kept.
        let kept: [u64; 2] = self.chunks.iter().fold([0, 0], |mut acc, c| {
            acc[c.dir as usize] += c.bytes.len() as u64;
            acc
        });
        self.offsets = [self.total[0] - kept[0], self.total[1] - kept[1]];
        let chunks: Vec<Chunk> = self.chunks.iter().cloned().collect();
        for c in &chunks {
            self.lay_out(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(width: usize, gap_ms: f64, show_tx: bool) -> HexStream {
        HexStream::new(Layout { width, gap_ms, show_tx })
    }

    #[test]
    fn rows_split_on_width_direction_and_gap() {
        let mut h = stream(4, 50.0, true);
        h.push(0.0, "t", Dir::Rx, b"abcdef");
        h.push(0.01, "t", Dir::Rx, b"gh"); // continues the half-full row
        h.push(0.02, "t", Dir::Tx, b"X"); // direction change: new row
        h.push(0.2, "t", Dir::Rx, b"i"); // after a gap: new row
        let rows: Vec<(Dir, u64, &[u8])> = h.rows.iter().map(|r| (r.dir, r.offset, r.bytes.as_slice())).collect();
        assert_eq!(
            rows,
            vec![
                (Dir::Rx, 0, &b"abcd"[..]),
                (Dir::Rx, 4, &b"efgh"[..]),
                (Dir::Tx, 0, &b"X"[..]),
                (Dir::Rx, 8, &b"i"[..]),
            ]
        );
    }

    #[test]
    fn relayout_and_hidden_tx() {
        let mut h = stream(4, 0.0, true);
        h.push(0.0, "t", Dir::Rx, b"abcdefgh");
        h.push(0.0, "t", Dir::Tx, b"XY");
        h.set_layout(Layout { width: 8, gap_ms: 0.0, show_tx: false });
        assert_eq!(h.rows.len(), 1);
        assert_eq!(h.rows[0].bytes, b"abcdefgh");
        assert_eq!(h.total, [8, 2]);
    }
}
