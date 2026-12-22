//! Move within a draft before browsing history. Cursor offsets are bytes,
//! but vertical motion preserves terminal columns across UTF-8 lines.

use super::App;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Direction shared by line navigation and history traversal.
#[derive(Clone, Copy)]
pub(super) enum Direction {
    /// Previous logical line or older entry.
    Up,
    /// Next logical line or newer entry.
    Down,
}

/// Return a byte boundary on the adjacent line or None at a draft edge.
/// The caller maintains a valid UTF-8 cursor. Stop before a wide character
/// if the requested column would split its terminal cells.
fn adjacent_cursor(input: &str, cursor: usize, direction: Direction) -> Option<usize> {
    let before = input.get(..cursor)?;
    let line_start = before.rfind('\n').map_or(0, |end| end + 1);
    let target_start = match direction {
        Direction::Up => {
            let previous = &input[..line_start.checked_sub(1)?];
            previous.rfind('\n').map_or(0, |end| end + 1)
        }
        Direction::Down => cursor + input[cursor..].find('\n')? + 1,
    };

    let mut remaining = before[line_start..].width();
    let mut target = target_start;
    for character in input[target_start..].chars().take_while(|&c| c != '\n') {
        let width = character.width().unwrap_or(0);
        if width > remaining {
            break;
        }
        remaining -= width;
        target += character.len_utf8();
    }
    Some(target)
}

impl App {
    /// Keep the original draft until Down moves beyond the newest history entry.
    pub(super) fn navigate(&mut self, direction: Direction) {
        if self.history_index.is_none()
            && let Some(cursor) = adjacent_cursor(&self.input, self.input_cursor, direction)
        {
            self.input_cursor = cursor;
            return;
        }

        match direction {
            Direction::Up => {
                let current = self.history_index.unwrap_or(self.history.len());
                let Some(older) = current.checked_sub(1) else {
                    return;
                };
                if self.history_index.is_none() {
                    self.draft_input = std::mem::take(&mut self.input);
                }
                self.history_index = Some(older);
            }
            Direction::Down => {
                let Some(current) = self.history_index else {
                    return;
                };
                self.history_index = (current + 1 < self.history.len()).then_some(current + 1);
            }
        }
        self.input = match self.history_index {
            Some(index) => self.history[index].clone(),
            None => std::mem::take(&mut self.draft_input),
        };
        self.input_cursor = self.input.len();
    }
}

#[cfg(test)]
mod tests {
    use super::{Direction::*, adjacent_cursor};

    /// One ASCII column lands before a wide glyph. Two land after it.
    #[test]
    fn vertical_motion_respects_wide_character_boundaries() {
        assert_eq!(adjacent_cursor("中文\nab", 8, Up), Some(0));
        assert_eq!(adjacent_cursor("中文\nab", 9, Up), Some(3));
        assert_eq!(adjacent_cursor("ab\n中文", 2, Down), Some(6));
        assert_eq!(adjacent_cursor("中\nabc", 3, Down), Some(6));
    }

    /// Empty lines remain reachable, including the final trailing line.
    #[test]
    fn only_outer_edges_fall_through_to_history() {
        assert_eq!(adjacent_cursor("a\n\n", 1, Down), Some(2));
        assert_eq!(adjacent_cursor("a\n\n", 2, Down), Some(3));
        assert_eq!(adjacent_cursor("a\n\n", 3, Down), None);
        assert_eq!(adjacent_cursor("a\n\n", 0, Up), None);
    }
}
