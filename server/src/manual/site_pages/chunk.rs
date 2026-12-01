/// Largest number of characters one stored section chunk holds.
pub const MAX_CHUNK_CHARS: usize = 1200;

const BREAKS: [&str; 10] = ["\n\n", "\n", "。", "．", "！", "？", ". ", "! ", "? ", " "];

/// Splits `text` into chunks of at most `max_chars` characters, preferring paragraph, line,
/// sentence, and word boundaries; only whitespace at a cut is dropped and 0 is treated as 1.
pub fn split_text(text: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (head, tail) = rest.split_at(cut_point(rest, max_chars));
        chunks.push(head.trim_end().to_owned());
        rest = tail.trim_start();
    }
    chunks
}

fn cut_point(text: &str, max_chars: usize) -> usize {
    let Some((limit, _)) = text.char_indices().nth(max_chars) else {
        return text.len();
    };
    let window = &text[..limit];
    BREAKS
        .iter()
        .find_map(|sep| {
            window
                .rfind(sep)
                .map(|i| i + sep.len())
                .filter(|&i| i > limit / 2)
        })
        .unwrap_or(limit)
}

#[cfg(test)]
mod tests;
