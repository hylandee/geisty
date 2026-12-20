//! Platform-independent key events and vim-style key notation (`<C-d>`).

/// A key press, already translated from the platform event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A printable character (with shift already applied: `G`, `$`).
    Char(char),
    /// Control plus a lowercase letter.
    Ctrl(char),
    /// Escape.
    Esc,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Return.
    Enter,
    /// Delete backwards.
    Backspace,
    /// Tab.
    Tab,
    /// Command plus a lowercase letter (Cmd-C, Cmd-V).
    Cmd(char),
}

/// Parses vim key notation such as `"3j<C-d>gg<Esc>"` into keys.
///
/// Supported names: `<C-x>`, `<D-x>` (Command), `<Esc>`, `<Up>`, `<Down>`, `<Left>`, `<Right>`,
/// `<PageUp>`, `<PageDown>`, `<CR>`, `<BS>`, `<Tab>`, `<lt>` (a literal `<`). Unknown `<...>` names
/// panic, since this is used for tests and config with fixed input.
pub fn parse_keys(notation: &str) -> Vec<Key> {
    let mut keys = Vec::with_capacity(notation.len());
    let mut rest = notation;
    while let Some(c) = rest.chars().next() {
        if c == '<'
            && let Some(end) = rest.find('>')
        {
            let name = &rest[1..end];
            keys.push(named_key(name).unwrap_or_else(|| panic!("unknown key name <{name}>")));
            rest = &rest[end + 1..];
            continue;
        }
        keys.push(Key::Char(c));
        rest = &rest[c.len_utf8()..];
    }
    keys
}

fn named_key(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    for (prefix, make) in [("c-", Key::Ctrl as fn(char) -> Key), ("d-", Key::Cmd)] {
        if let Some(ch) = lower.strip_prefix(prefix) {
            let mut chars = ch.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) => Some(make(c)),
                _ => None,
            };
        }
    }
    Some(match lower.as_str() {
        "esc" => Key::Esc,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "cr" | "enter" => Key::Enter,
        "bs" => Key::Backspace,
        "tab" => Key::Tab,
        "lt" => Key::Char('<'),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_named_keys() {
        assert_eq!(
            parse_keys("3j<C-d>g<Esc><lt>"),
            vec![
                Key::Char('3'),
                Key::Char('j'),
                Key::Ctrl('d'),
                Key::Char('g'),
                Key::Esc,
                Key::Char('<'),
            ]
        );
    }

    #[test]
    fn named_keys_are_case_insensitive() {
        assert_eq!(parse_keys("<c-U><DOWN>"), vec![Key::Ctrl('u'), Key::Down]);
    }

    #[test]
    fn parses_editing_keys() {
        assert_eq!(
            parse_keys("<CR><BS><Tab><D-v>"),
            vec![Key::Enter, Key::Backspace, Key::Tab, Key::Cmd('v')]
        );
    }

    #[test]
    fn unterminated_angle_bracket_is_literal() {
        assert_eq!(parse_keys("<a"), vec![Key::Char('<'), Key::Char('a')]);
    }

    #[test]
    #[should_panic(expected = "unknown key name <nope>")]
    fn unknown_names_panic() {
        parse_keys("<nope>");
    }
}
