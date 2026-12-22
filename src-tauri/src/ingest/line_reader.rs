use super::contract::{ANCHOR_WINDOW_BYTES, MAX_LINE_BYTES, READ_CHUNK_BYTES};
use super::crypto::sha256_buffer;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone)]
pub enum LineChunkItem {
    Line {
        offset: u64,
        byte_length: u64,
        text: String,
    },
    Oversized {
        offset: u64,
        byte_length: u64,
    },
}

#[derive(Debug, Clone)]
pub struct ReadLinesOptions {
    pub start_offset: u64,
    pub max_line_bytes: usize,
    pub chunk_bytes: usize,
    pub allow_incomplete_final_line: bool,
    pub allow_valid_json_final_line: bool,
    pub max_items: usize,
}

impl Default for ReadLinesOptions {
    fn default() -> Self {
        Self {
            start_offset: 0,
            max_line_bytes: MAX_LINE_BYTES,
            chunk_bytes: READ_CHUNK_BYTES,
            allow_incomplete_final_line: false,
            allow_valid_json_final_line: false,
            max_items: usize::MAX,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReadLinesResult {
    pub items: Vec<LineChunkItem>,
    pub next_offset: u64,
    pub bytes_read: u64,
    pub has_partial_line: bool,
    pub partial_line_offset: Option<u64>,
    pub partial_line_bytes: u64,
    pub file_size: u64,
    pub eof: bool,
}

fn decode_line_buffer(buf: &[u8], strip_bom: bool) -> String {
    let mut start = 0usize;
    let mut end = buf.len();
    if strip_bom && end >= 3 && buf[0] == 0xef && buf[1] == 0xbb && buf[2] == 0xbf {
        start = 3;
    }
    if end > start && buf[end - 1] == 0x0d {
        end -= 1;
    }
    String::from_utf8_lossy(&buf[start..end]).into_owned()
}

fn is_complete_valid_json_object(trimmed: &str) -> bool {
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return false;
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(serde_json::Value::Object(_)) => true,
        _ => false,
    }
}

fn concat_buffers(buffers: &[Vec<u8>], total_len: usize) -> Vec<u8> {
    if buffers.is_empty() {
        return Vec::new();
    }
    if buffers.len() == 1 {
        return buffers[0].clone();
    }
    let mut out = Vec::with_capacity(total_len);
    for buf in buffers {
        out.extend_from_slice(buf);
    }
    out
}

pub fn read_jsonl_lines_from_file(file: &mut File, options: &ReadLinesOptions) -> anyhow::Result<ReadLinesResult> {
    let max_line_bytes = if options.max_line_bytes == 0 {
        MAX_LINE_BYTES
    } else {
        options.max_line_bytes
    };
    let chunk_bytes = if options.chunk_bytes == 0 {
        READ_CHUNK_BYTES
    } else {
        options.chunk_bytes
    };
    let max_items = if options.max_items == 0 {
        usize::MAX
    } else {
        options.max_items
    };
    let file_size = file.metadata()?.len();
    let mut cursor = options.start_offset;
    if cursor >= file_size {
        return Ok(ReadLinesResult {
            items: Vec::new(),
            next_offset: cursor,
            bytes_read: 0,
            has_partial_line: false,
            partial_line_offset: None,
            partial_line_bytes: 0,
            file_size,
            eof: true,
        });
    }
    let mut items: Vec<LineChunkItem> = Vec::new();
    let buf_len = std::cmp::min(chunk_bytes, std::cmp::max(16, (file_size - cursor) as usize));
    let mut read_buf = vec![0u8; buf_len];
    let mut line_start_offset = cursor;
    let mut line_buffers: Vec<Vec<u8>> = Vec::new();
    let mut line_byte_len: usize = 0;
    let mut skipping_oversized = false;
    let mut committed_offset = cursor;
    let mut reached_item_cap = false;
    while cursor < file_size && !reached_item_cap {
        let to_read = std::cmp::min(read_buf.len() as u64, file_size - cursor) as usize;
        file.seek(SeekFrom::Start(cursor))?;
        let n = file.read(&mut read_buf[..to_read])?;
        if n == 0 {
            break;
        }
        let mut chunk_pos = 0usize;
        while chunk_pos < n {
            let nl_idx = read_buf[chunk_pos..n].iter().position(|b| *b == 0x0a).map(|i| chunk_pos + i);
            let found_newline = nl_idx.is_some();
            let seg_end = nl_idx.unwrap_or(n);
            let seg_len = seg_end - chunk_pos;
            if skipping_oversized {
                line_byte_len += seg_len + if found_newline { 1 } else { 0 };
                if found_newline {
                    items.push(LineChunkItem::Oversized {
                        offset: line_start_offset,
                        byte_length: line_byte_len as u64,
                    });
                    committed_offset = cursor + nl_idx.unwrap() as u64 + 1;
                    line_start_offset = committed_offset;
                    line_buffers.clear();
                    line_byte_len = 0;
                    skipping_oversized = false;
                    if items.len() >= max_items {
                        reached_item_cap = true;
                        break;
                    }
                }
            } else {
                let projected_len = line_byte_len + seg_len;
                if projected_len > max_line_bytes {
                    line_buffers.clear();
                    line_byte_len = projected_len + if found_newline { 1 } else { 0 };
                    if found_newline {
                        items.push(LineChunkItem::Oversized {
                            offset: line_start_offset,
                            byte_length: line_byte_len as u64,
                        });
                        committed_offset = cursor + nl_idx.unwrap() as u64 + 1;
                        line_start_offset = committed_offset;
                        line_byte_len = 0;
                        skipping_oversized = false;
                        if items.len() >= max_items {
                            reached_item_cap = true;
                            break;
                        }
                    } else {
                        skipping_oversized = true;
                    }
                } else {
                    if seg_len > 0 {
                        line_buffers.push(read_buf[chunk_pos..seg_end].to_vec());
                        line_byte_len += seg_len;
                    }
                    if found_newline {
                        let full_line_buf = concat_buffers(&line_buffers, line_byte_len);
                        let raw_byte_length = (line_byte_len + 1) as u64;
                        let text = decode_line_buffer(&full_line_buf, line_start_offset == 0);
                        items.push(LineChunkItem::Line {
                            offset: line_start_offset,
                            byte_length: raw_byte_length,
                            text,
                        });
                        committed_offset = cursor + nl_idx.unwrap() as u64 + 1;
                        line_start_offset = committed_offset;
                        line_buffers.clear();
                        line_byte_len = 0;
                        if items.len() >= max_items {
                            reached_item_cap = true;
                            break;
                        }
                    }
                }
            }
            chunk_pos = if found_newline { nl_idx.unwrap() + 1 } else { n };
        }
        cursor += n as u64;
    }
    let mut has_partial_line = false;
    let mut partial_line_offset = None;
    let mut partial_line_bytes = 0u64;
    if !reached_item_cap && (line_byte_len > 0 || skipping_oversized) {
        if options.allow_incomplete_final_line {
            if skipping_oversized {
                items.push(LineChunkItem::Oversized {
                    offset: line_start_offset,
                    byte_length: line_byte_len as u64,
                });
            } else {
                let full_line_buf = concat_buffers(&line_buffers, line_byte_len);
                let text = decode_line_buffer(&full_line_buf, line_start_offset == 0);
                items.push(LineChunkItem::Line {
                    offset: line_start_offset,
                    byte_length: line_byte_len as u64,
                    text,
                });
            }
            committed_offset = cursor;
        } else if options.allow_valid_json_final_line && !skipping_oversized {
            let full_line_buf = concat_buffers(&line_buffers, line_byte_len);
            let text = decode_line_buffer(&full_line_buf, line_start_offset == 0);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                committed_offset = cursor;
            } else if is_complete_valid_json_object(trimmed) {
                items.push(LineChunkItem::Line {
                    offset: line_start_offset,
                    byte_length: line_byte_len as u64,
                    text,
                });
                committed_offset = cursor;
            } else {
                has_partial_line = true;
                partial_line_offset = Some(line_start_offset);
                partial_line_bytes = line_byte_len as u64;
            }
        } else {
            has_partial_line = true;
            partial_line_offset = Some(line_start_offset);
            partial_line_bytes = line_byte_len as u64;
        }
    }
    let eof = !reached_item_cap || committed_offset >= file_size;
    let bytes_read = if reached_item_cap {
        committed_offset.saturating_sub(options.start_offset)
    } else {
        cursor.saturating_sub(options.start_offset)
    };
    Ok(ReadLinesResult {
        items,
        next_offset: committed_offset,
        bytes_read,
        has_partial_line,
        partial_line_offset,
        partial_line_bytes,
        file_size,
        eof,
    })
}

pub fn compute_end_anchor_hash(file: &mut File, offset: u64) -> anyhow::Result<Option<String>> {
    if offset == 0 {
        return Ok(None);
    }
    let window_len = std::cmp::min(offset, ANCHOR_WINDOW_BYTES as u64) as usize;
    let start = offset - window_len as u64;
    let mut buf = vec![0u8; window_len];
    file.seek(SeekFrom::Start(start))?;
    let n = file.read(&mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(sha256_buffer(&buf[..n])))
}
