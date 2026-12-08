//! Expression-text helpers for the keypad: find the last operand, pretty-print for the display,
//! normalise pasted text. Pure Rust, no Win32 types.
use crate::eval::canon_number;
use crate::num::{group, Locale};

fn is_operand_char(c: char) -> bool {
    c.is_alphanumeric() || c == '.' || c == ','
}

/// Byte index where the last operand of `s` starts ("2+sin(30)" -> 2, "12*34" -> 3), or None when
/// the text does not end with an operand.
pub fn last_operand_start(s: &str) -> Option<usize> {
    let cs: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = cs.len();
    while i > 0 && cs[i - 1].1 == ' ' {
        i -= 1;
    }
    while i > 0 && matches!(cs[i - 1].1, '!' | '%') {
        i -= 1;
    }
    if i == 0 {
        return None;
    }
    let end = i;
    if cs[i - 1].1 == ')' {
        let mut depth = 0;
        while i > 0 {
            i -= 1;
            match cs[i].1 {
                ')' => depth += 1,
                '(' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        // function name in front of the group
        while i > 0 && cs[i - 1].1.is_alphabetic() {
            i -= 1;
        }
    } else {
        loop {
            while i > 0 && is_operand_char(cs[i - 1].1) {
                i -= 1;
            }
            // exponent sign inside a number: 1E-5
            if i >= 3 && i < end && matches!(cs[i - 1].1, '+' | '-') && cs[i - 2].1 == 'E' && cs[i - 3].1.is_ascii_digit() {
                i -= 2;
                continue;
            }
            break;
        }
        if i == end {
            return None;
        }
    }
    Some(cs[i].0)
}

/// Wrap the last operand in `prefix(...)`, or start a new call when there is none.
pub fn apply_func(s: &mut String, prefix: &str) {
    match last_operand_start(s) {
        Some(i) => {
            let operand = s[i..].trim_end().to_string();
            s.truncate(i);
            s.push_str(prefix);
            if operand.starts_with('(') && operand.ends_with(')') {
                s.push_str(&operand);
            } else {
                s.push('(');
                s.push_str(&operand);
                s.push(')');
            }
        }
        None => {
            s.push_str(prefix);
            s.push('(');
        }
    }
}

/// Toggle the sign of the last operand (the +/- key).
pub fn toggle_sign(s: &mut String) {
    let Some(i) = last_operand_start(s) else {
        if s.ends_with('-') && is_unary_minus(s, s.len() - 1) {
            s.pop();
        } else {
            s.push('-');
        }
        return;
    };
    if i > 0 && s[..i].ends_with('-') && is_unary_minus(s, i - 1) {
        s.remove(i - 1);
    } else {
        s.insert(i, '-');
    }
}

/// Is the '-' at byte `at` a sign (start of text or after an operator) rather than a subtraction?
fn is_unary_minus(s: &str, at: usize) -> bool {
    match s[..at].trim_end().chars().next_back() {
        None => true,
        Some(c) => "(+-*/^&|~<>".contains(c),
    }
}

/// Remove the last operand (CE).
pub fn clear_entry(s: &mut String) {
    if let Some(i) = last_operand_start(s) {
        s.truncate(i);
    }
}

/// Backspace: one character, or a whole word such as "sin(" or " mod ".
pub fn backspace(s: &mut String) {
    let Some(c) = s.pop() else { return };
    if c == '(' || c == ' ' || c.is_lowercase() {
        while s.chars().next_back().is_some_and(|c| c.is_lowercase()) {
            s.pop();
        }
        if c == ' ' && s.ends_with(' ') {
            s.pop();
        }
    }
}

/// Does inserting `text` after a finished calculation start a new one (operand) instead of
/// continuing from the result (operator)?
pub fn starts_operand(text: &str) -> bool {
    match text.chars().next() {
        Some('E') => false,
        Some(c) => c.is_alphanumeric() || "(.,~\u{221a}\u{3c0}".contains(c),
        None => false,
    }
}

fn pretty_number(run: &str, loc: &Locale) -> String {
    let trailing = run.ends_with(['.', ',']);
    let Some(canon) = canon_number(run.trim_end_matches(['.', ','])) else { return run.to_string() };
    let (int, frac) = canon.split_once('.').unwrap_or((&canon, ""));
    let mut out = group(int, 3, loc.grp);
    if !frac.is_empty() || trailing {
        if int.is_empty() {
            out.push('0');
        }
        out.push(loc.dec);
        out.push_str(frac);
    }
    out
}

/// Expression as shown above the result: locale digit grouping, real operator glyphs, spacing.
pub fn pretty(s: &str, loc: &Locale, prog: bool) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() * 2);
    let spaced = |out: &mut String, t: &str| {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(t);
        out.push(' ');
    };
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let prev = out.trim_end().chars().next_back();
        let after_operand = prev.is_some_and(|p| p.is_alphanumeric() || matches!(p, ')' | '%' | '!' | '.' | ',' | '\u{3c0}'));
        let in_exponent = i >= 2 && cs[i - 1] == 'E' && cs[i - 2].is_ascii_digit();
        // 0xFF / 0b1010 literals and digits glued to a word are copied as typed
        let radix = c == '0' && cs.get(i + 1).is_some_and(|n| matches!(n.to_ascii_lowercase(), 'x' | 'b' | 'o'));
        if !prog && (radix || (c.is_ascii_digit() && i > 0 && cs[i - 1].is_alphabetic() && cs[i - 1] != 'E')) {
            let mut j = i;
            while j < cs.len() && cs[j].is_ascii_alphanumeric() {
                j += 1;
            }
            out.extend(&cs[i..j]);
            i = j;
            continue;
        }
        if !prog && (c.is_ascii_digit() || c == '.' || c == ',') {
            let mut j = i;
            while j < cs.len() && (cs[j].is_ascii_digit() || cs[j] == '.' || cs[j] == ',') {
                j += 1;
            }
            let run: String = cs[i..j].iter().collect();
            out.push_str(&if in_exponent || (i >= 1 && cs[i - 1] == 'E') { run } else { pretty_number(&run, loc) });
            i = j;
            continue;
        }
        if c.is_alphabetic() {
            let mut j = i;
            while j < cs.len() && cs[j].is_alphabetic() {
                j += 1;
            }
            let word: String = cs[i..j].iter().collect();
            match word.as_str() {
                "pi" => out.push('\u{3c0}'),
                "sqrt" => out.push('\u{221a}'),
                "cbrt" => out.push('\u{221b}'),
                _ if prog => out.push_str(&word.to_uppercase()),
                _ => out.push_str(&word),
            }
            i = j;
            continue;
        }
        i += 1;
        match c {
            '*' => spaced(&mut out, "\u{d7}"),
            '/' => spaced(&mut out, "\u{f7}"),
            '+' if in_exponent => out.push('+'),
            '-' if in_exponent => out.push('-'),
            '+' if after_operand => spaced(&mut out, "+"),
            '-' if after_operand => spaced(&mut out, "\u{2212}"),
            '-' => out.push('\u{2212}'),
            '&' => spaced(&mut out, "AND"),
            '|' => spaced(&mut out, "OR"),
            '^' if prog => spaced(&mut out, "XOR"),
            '%' if prog => spaced(&mut out, "%"),
            '~' => out.push_str("NOT "),
            '<' | '>' if cs.get(i) == Some(&c) => {
                i += 1;
                spaced(&mut out, if c == '<' { "<<" } else { ">>" });
            }
            ' ' => {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            }
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

/// Clean up pasted text: one line, locale-aware numbers ("1.234,56" in pt-BR, "1,234.56" in
/// en-US) rewritten without grouping, "1e-5" exponents marked with `E`, trailing "=" dropped.
pub fn norm_paste(text: &str, loc: &Locale) -> String {
    let flat: String = text.chars().filter(|c| !c.is_control()).map(|c| if c == '\u{a0}' || c == '\u{202f}' { ' ' } else { c }).take(256).collect();
    let cs: Vec<char> = flat.trim().trim_end_matches('=').trim().chars().collect();
    let mut out = String::with_capacity(cs.len());
    let mut i = 0;
    let digit_at = |i: usize| cs.get(i).is_some_and(|c| c.is_ascii_digit());
    while i < cs.len() {
        let c = cs[i];
        // leave 0x.. / hex words alone
        if c.is_ascii_digit() || ((c == '.' || c == ',') && digit_at(i + 1)) {
            let word_before = i > 0 && cs[i - 1].is_alphanumeric();
            let mut j = i;
            while j < cs.len() && (cs[j].is_ascii_digit() || ((cs[j] == '.' || cs[j] == ',') && digit_at(j + 1))) {
                j += 1;
            }
            let run: String = cs[i..j].iter().collect();
            i = j;
            if word_before || (i < cs.len() && cs[i].is_alphabetic() && !matches!(cs[i], 'e' | 'E')) {
                out.push_str(&run);
                continue;
            }
            out.push_str(&paste_number(&run, loc));
            // 1e-5 / 1E5 exponent
            if i < cs.len() && matches!(cs[i], 'e' | 'E') {
                let k = if matches!(cs.get(i + 1), Some('+' | '-')) { i + 2 } else { i + 1 };
                if digit_at(k) {
                    out.push('E');
                    i += 1;
                }
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn paste_number(run: &str, loc: &Locale) -> String {
    let seps: Vec<char> = run.chars().filter(|c| !c.is_ascii_digit()).collect();
    let canon = if seps.len() == 1 && seps[0] == loc.grp && loc.grp != loc.dec {
        // "1.234" in pt-BR / "1,234" in en-US: digit grouping when it looks like it
        let (a, b) = run.split_once(seps[0]).unwrap_or((run, ""));
        if b.len() == 3 && !a.is_empty() && a.len() <= 3 && !a.starts_with('0') {
            Some(format!("{a}{b}"))
        } else {
            canon_number(run)
        }
    } else {
        canon_number(run)
    };
    match canon {
        Some(c) => c.replace('.', &loc.dec.to_string()),
        None => run.to_string(),
    }
}
