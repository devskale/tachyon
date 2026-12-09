//! How names and typed text become comparable words.
//!
//! Every name and every query goes through the same steps: lower case, accents off, a few letters written out
//! (ß as ss, æ as ae), anything that is not a letter or a digit becomes a space. Scripts without spaces between
//! words (Chinese, Japanese, Thai, Khmer, Lao, Burmese) are cut into overlapping pairs of characters. On top of
//! that a shard can turn on rules of the languages spoken in its country: abbreviations ("Str." is "Straße",
//! "Street" is "St"), umlauts written out ("oe" as "ö"), and compound street names split before their last part.
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

pub const DE: u32 = 1;
pub const EN: u32 = 2;
pub const FR: u32 = 4;
pub const NL: u32 = 8;
pub const ES: u32 = 16;
pub const PT: u32 = 32;
pub const IT: u32 = 64;

/// The language rules a country's shard turns on.
pub fn country_langs(cc: &str) -> u32 {
    match cc {
        "de" | "at" | "li" => DE,
        "ch" => DE | FR | IT,
        "lu" => DE | FR,
        "be" => NL | FR,
        "nl" | "sr" => NL,
        "fr" | "mc" | "sn" | "ci" | "ml" | "bf" | "ne" | "tg" | "bj" | "cm" | "ga" | "cg" | "cd" | "mg" | "ht" => FR,
        "gb" | "ie" | "us" | "au" | "nz" | "za" | "in" | "sg" | "ng" | "gh" | "ke" | "ph" | "jm" | "im" | "gg" | "je" => EN,
        "ca" => EN | FR,
        "es" | "mx" | "ar" | "cl" | "co" | "pe" | "ve" | "ec" | "bo" | "py" | "uy" | "cr" | "pa" | "gt" | "hn" | "ni" | "sv" | "do"
        | "cu" => ES,
        "pt" | "br" | "ao" | "mz" => PT,
        "it" | "sm" | "va" => IT,
        _ => 0,
    }
}

pub fn is_ngram_script(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF      // Thai, Lao
        | 0x1000..=0x109F    // Burmese
        | 0x1780..=0x17FF    // Khmer
        | 0x3040..=0x30FF    // Hiragana, Katakana
        | 0xFF66..=0xFF9F    // Half-width Katakana
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F // Han
    )
}

/// Half-width katakana (U+FF66..=U+FF9D) mapped to hiragana (U+FF70 is the long-vowel bar, dropped).
const HALFWIDTH_KANA: [char; 56] = [
    'を', 'ぁ', 'ぃ', 'ぅ', 'ぇ', 'ぉ', 'ゃ', 'ゅ', 'ょ', 'っ', 'ー', 'あ', 'い', 'う', 'え', 'お', 'か', 'き', 'く', 'け', 'こ', 'さ', 'し', 'す',
    'せ', 'そ', 'た', 'ち', 'つ', 'て', 'と', 'な', 'に', 'ぬ', 'ね', 'の', 'は', 'ひ', 'ふ', 'へ', 'ほ', 'ま', 'み', 'む', 'め', 'も', 'や', 'ゆ',
    'よ', 'ら', 'り', 'る', 'れ', 'ろ', 'わ', 'ん',
];

/// Lower case, accents off, anything but letters and digits a space, single spaces.
pub fn fold(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let put = |c: char, out: &mut String| match c {
        'ß' => out.push_str("ss"),
        'æ' => out.push_str("ae"),
        'œ' => out.push_str("oe"),
        'þ' => out.push_str("th"),
        'ø' => out.push('o'),
        'ł' => out.push('l'),
        'đ' | 'ð' => out.push('d'),
        'ı' => out.push('i'),
        'ħ' => out.push('h'),
        'ŧ' => out.push('t'),
        // Arabic and Persian letters written several ways
        'ى' | 'ی' => out.push('ي'),
        'ة' => out.push('ه'),
        'ک' => out.push('ك'),
        'ـ' => {}
        // Greek final sigma
        'ς' => out.push('σ'),
        c if c.is_alphanumeric() => out.push(c),
        // marks that belong to the letter in Indic and South-East Asian scripts
        c if c as u32 >= 0x900 && is_combining_mark(c) => out.push(c),
        _ => {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ')
            }
        }
    };
    for c in t.chars().flat_map(char::to_lowercase) {
        // Japanese as typed on any keyboard: full-width letters and digits as plain ones, full- and half-width
        // katakana as hiragana, voiced marks and the long-vowel bar dropped (が as か, タワー and ﾀﾜｰ as たわ)
        if matches!(c as u32, 0xFF9E | 0xFF9F) {
            continue;
        }
        let c = match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            0x3000 | 0xFF65 => ' ',
            0x30A1..=0x30F6 => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            0xFF66..=0xFF9D => HALFWIDTH_KANA[(c as u32 - 0xFF66) as usize],
            _ => c,
        };
        if c == 'ー' || c == '〒' {
            continue;
        }
        if matches!(c as u32, 0x3041..=0x3096) {
            if let Some(base) = std::iter::once(c).nfd().next() {
                put(base, &mut out);
            }
            continue;
        }
        let c = c.to_lowercase().next().unwrap_or(c);
        if c.is_ascii() {
            put(c, &mut out);
        } else if (c as u32) < 0x900 {
            // Latin, Greek, Cyrillic, Hebrew, Arabic: decomposed, the accents and vowel points dropped
            for d in std::iter::once(c).nfd() {
                if !is_combining_mark(d) {
                    put(d, &mut out);
                }
            }
        } else {
            put(c, &mut out);
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

// (written, canonical): both sides of a search are rewritten the same way
const ABBR_DE: &[(&str, &str)] = &[
    ("str", "strasse"),
    ("st", "sankt"),
    ("hbf", "hauptbahnhof"),
    ("bhf", "bahnhof"),
    ("pl", "platz"),
    ("dr", "doktor"),
    ("prof", "professor"),
];
const ABBR_EN: &[(&str, &str)] = &[
    ("street", "st"),
    ("saint", "st"),
    ("road", "rd"),
    ("avenue", "ave"),
    ("av", "ave"),
    ("boulevard", "blvd"),
    ("drive", "dr"),
    ("doctor", "dr"),
    ("lane", "ln"),
    ("court", "ct"),
    ("square", "sq"),
    ("highway", "hwy"),
    ("place", "pl"),
    ("mount", "mt"),
    ("station", "stn"),
];
/// English cardinal and intercardinal directional aliases (`n` <-> `north`, `nw` <-> `northwest`, etc.).
/// Expanded at query time rather than folded at index time so existing shards work without rebuilding,
/// `'s` possessives stay separate from `south`, and literal letter streets (`Avenue N`, `E Street`) keep
/// exact priority over `North`/`East`.
pub const DIR_EN: &[(&str, &str)] = &[
    ("n", "north"),
    ("s", "south"),
    ("e", "east"),
    ("w", "west"),
    ("ne", "northeast"),
    ("nw", "northwest"),
    ("se", "southeast"),
    ("sw", "southwest"),
];

pub fn directional_alt(w: &str, langs: u32) -> Option<&'static str> {
    if langs & EN == 0 || w.len() > 9 {
        return None;
    }
    for &(short, long) in DIR_EN {
        if w == short {
            return Some(long);
        }
        if w == long {
            return Some(short);
        }
    }
    None
}
const ABBR_FR: &[(&str, &str)] = &[
    ("avenue", "av"),
    ("boulevard", "bd"),
    ("boul", "bd"),
    ("saint", "st"),
    ("sainte", "ste"),
    ("place", "pl"),
    ("docteur", "dr"),
    ("general", "gal"),
];
const ABBR_NL: &[(&str, &str)] = &[("str", "straat"), ("st", "sint"), ("dr", "dokter")];
const ABBR_ES: &[(&str, &str)] = &[("avenida", "av"), ("avda", "av"), ("doctor", "dr"), ("santa", "sta")];
const ABBR_PT: &[(&str, &str)] = &[("avenida", "av"), ("doutor", "dr"), ("rua", "r"), ("santa", "sta")];
const ABBR_IT: &[(&str, &str)] = &[("piazza", "pza"), ("santa", "sta"), ("dottor", "dr")];

fn tables(langs: u32) -> impl Iterator<Item = &'static [(&'static str, &'static str)]> {
    [(DE, ABBR_DE), (EN, ABBR_EN), (FR, ABBR_FR), (NL, ABBR_NL), (ES, ABBR_ES), (PT, ABBR_PT), (IT, ABBR_IT)]
        .into_iter()
        .filter(move |(l, _)| langs & l != 0)
        .map(|(_, t)| t)
}

/// "oe" written for "ö": both sides the same way, so Schoenbrunn, Schönbrunn and Schonbrunn are one word.
fn umlaut(w: &str) -> String {
    if !(w.contains("ae") || w.contains("oe") || w.contains("ue")) {
        return w.to_string();
    }
    w.replace("ae", "a").replace("oe", "o").replace("ue", "u")
}

/// A folded word as the index keeps it.
pub fn canon(w: &str, langs: u32) -> String {
    for t in tables(langs) {
        if let Some((_, to)) = t.iter().find(|(from, _)| *from == w) {
            return if langs & DE != 0 { umlaut(to) } else { to.to_string() };
        }
    }
    if langs & DE != 0 {
        // "Hauptstr" is "Hauptstraße"
        if w.len() > 5 && w.ends_with("str") {
            return umlaut(&format!("{w}asse"));
        }
        return umlaut(w);
    }
    w.to_string()
}

/// While a word is still being typed: the canonical words whose written form it begins ("stree" begins
/// "street", which the index keeps as "st").
pub fn prefix_alts(w: &str, langs: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if w.len() < 2 {
        return out;
    }
    for t in tables(langs) {
        for (from, to) in t {
            if from.len() > w.len() && from.starts_with(w) && !to.starts_with(w) && !out.contains(to) {
                out.push(*to);
            }
        }
    }
    if langs & EN != 0 {
        for &(short, long) in DIR_EN {
            if long.len() > w.len() && long.starts_with(w) && !short.starts_with(w) && !out.contains(&short) {
                out.push(short);
            }
        }
    }
    out
}

/// The words of a name or a query, in the index's form.
pub fn words(t: &str, langs: u32) -> Vec<String> {
    // (full-width digits, dashes between digits, and Japanese block numbers written in kanji)
    let folded = if t.is_ascii() { fold(t) } else { fold(&normalize_numbers(t)) };
    let mut out = Vec::new();
    for w in folded.split(' ').filter(|w| !w.is_empty()) {
        if w.is_ascii() || !w.chars().any(is_ngram_script) {
            out.push(canon(w, langs));
            continue;
        }
        // runs of a script without spaces become overlapping pairs; the rest stay words
        let chars: Vec<char> = w.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ng = is_ngram_script(chars[i]) || (chars[i] as u32 >= 0x900 && is_combining_mark(chars[i]));
            let mut j = i;
            while j < chars.len() && (is_ngram_script(chars[j]) || (chars[j] as u32 >= 0x900 && is_combining_mark(chars[j]))) == ng {
                j += 1;
            }
            let run = &chars[i..j];
            if !ng {
                out.push(canon(&run.iter().collect::<String>(), langs));
            } else if run.len() == 1 {
                out.push(run[0].to_string());
            } else {
                for p in run.windows(2) {
                    out.push(p.iter().collect());
                }
            }
            i = j;
        }
    }
    out
}

/// A query as the search reads it: the text, and the house numbers apart from it.
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    /// the query without its house numbers: its words, and numbers that are part of a name (`266` in `国道266号`,
    /// `101` in `US-101`), are all required
    pub text: String,
    /// house numbers as normalised for the index (`norm_num`), and how many digits lead
    pub nums: Vec<(String, usize)>,
}

const KANJI_DIGITS: &str = "〇一二三四五六七八九";

/// Kanji numerals up to 99 written as digits ("二十三" as "23"); None when `t` is not such a numeral.
fn kanji_number(t: &[char]) -> Option<u32> {
    let d = |c: char| KANJI_DIGITS.chars().position(|k| k == c).map(|v| v as u32);
    match t {
        [a] => d(*a).or((*a == '十').then_some(10)),
        ['十', b] => d(*b).map(|v| 10 + v),
        [a, '十'] => d(*a).map(|v| v * 10),
        [a, '十', b] => Some(d(*a)? * 10 + d(*b)?),
        _ => None,
    }
}

/// Numbers as people type them anywhere: full-width digits and letters as plain ones, the dashes between digits
/// as `-`; Japanese block numbers in their written forms (`三丁目` as `3丁目`, `604番3号` and `604番地3` as `604-3`).
pub fn normalize_numbers(q: &str) -> String {
    let mut chars: Vec<char> = q
        .chars()
        .map(|c| match c as u32 {
            0xFF01..=0xFF5E => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect();
    // kanji numerals before 丁目, 番地, 番 or 号
    let mut i = 0;
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    while i < chars.len() {
        let j = (i..chars.len()).find(|&k| !(KANJI_DIGITS.contains(chars[k]) || chars[k] == '十')).unwrap_or(chars.len());
        if j > i && j - i <= 3 && j < chars.len() && matches!(chars[j], '丁' | '番' | '号') {
            if let Some(n) = kanji_number(&chars[i..j]) {
                out.extend(n.to_string().chars());
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    chars = out;
    let digit = |c: Option<&char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let prev = out.last();
        // a dash of any kind between digits
        if matches!(c, '−' | '‐' | '‑' | '‒' | '–' | '—' | 'ー' | '―' | '－' | 'ｰ') && digit(prev) && digit(chars.get(i + 1)) {
            out.push('-');
            i += 1;
            continue;
        }
        // 番地 or 番 between digits
        if c == '番' && digit(prev) {
            let skip = if chars.get(i + 1) == Some(&'地') { 2 } else { 1 };
            if digit(chars.get(i + skip)) {
                out.push('-');
                i += skip;
                continue;
            }
            if chars.get(i + skip).is_none_or(|c| c.is_whitespace() || *c == ',') {
                // (the block alone: "604番地")
                i += skip;
                continue;
            }
        }
        // 号 closing a block and house ("604-3号")
        if c == '号' && digit(prev) {
            let tail: String = out.iter().rev().take_while(|c| c.is_ascii_digit() || **c == '-').collect();
            if tail.contains('-') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

/// Splits a query into its text and its house numbers. A house number stands alone (`12`, `12a`, `12 a`, `4/2`,
/// `12-14`) or closes a run of Chinese or Japanese characters (`丸の内1-9-1`); a number inside a word or a name
/// stays text.
pub fn parse(q: &str) -> Parsed {
    let q = normalize_numbers(q);
    let mut out = Parsed::default();
    for seg in q.split([',', ';']) {
        let tokens: Vec<&str> = seg.split_whitespace().collect();
        let mut attach_letter = false;
        let mut seg_has_text = false;
        for (idx, &raw) in tokens.iter().enumerate() {
            let t = raw.trim_matches(|c: char| !c.is_alphanumeric());
            if t.is_empty() {
                attach_letter = false;
                continue;
            }
            if attach_letter && raw.len() == 1 && raw.as_bytes()[0].is_ascii_alphabetic() {
                let is_dir = matches!(raw.as_bytes()[0].to_ascii_lowercase(), b'n' | b's' | b'e' | b'w');
                let alpha_after = if is_dir {
                    tokens[idx + 1..]
                        .iter()
                        .map(|s| s.trim_matches(|c: char| !c.is_alphanumeric()))
                        .take_while(|s| !s.is_empty() && s.chars().next().is_some_and(char::is_alphabetic))
                        .count()
                } else {
                    0
                };
                // Keep cardinal directionals (N/S/E/W) separate when followed by street words ("350 N State St",
                // "Salt Lake City, 350 N State St"), while preserving European house-number suffixes ("12 e",
                // "12 e, Wien", "Hauptstraße 12 e Wien", "12 A Hauptstraße").
                let directional_prefix = is_dir && ((!seg_has_text && alpha_after >= 1) || alpha_after >= 2);
                if !directional_prefix {
                    if let Some((num, _)) = out.nums.last_mut() {
                        num.push(raw.as_bytes()[0].to_ascii_lowercase() as char);
                    }
                    attach_letter = false;
                    continue;
                }
            }
            attach_letter = false;
            if t.starts_with(|c: char| c.is_ascii_digit()) {
                let lead = t.bytes().take_while(u8::is_ascii_digit).count();
                let norm = crate::build::norm_num(t);
                // Attach a following single ASCII letter ("12 a" -> "12a") when the token ends with a digit
                // and is not a standalone postcode before any street or place text.
                let trailing_digit = norm.bytes().last().is_some_and(|b| b.is_ascii_digit());
                let postcode_like = lead >= 5 || (lead == 4 && out.text.is_empty());
                attach_letter = trailing_digit && !postcode_like;
                out.nums.push((norm, lead));
                // (a word after a dash stays text: "3-chome")
                for part in t.split(['-', '/', '.']).skip(1) {
                    if part.chars().count() >= 2 && part.chars().all(char::is_alphabetic) {
                        out.text.push_str(part);
                        out.text.push(' ');
                        seg_has_text = true;
                        attach_letter = false;
                    }
                }
                continue;
            }
            // a number at the end of a run of characters without spaces: digits, then dashes and digits
            let cs: Vec<(usize, char)> = t.char_indices().collect();
            let mut k = cs.len();
            while k > 0 && (cs[k - 1].1.is_ascii_digit() || (cs[k - 1].1 == '-' && k < cs.len() && cs[k].1.is_ascii_digit())) {
                k -= 1;
            }
            if k > 0 && k < cs.len() && cs[k].1.is_ascii_digit() && is_ngram_script(cs[k - 1].1) {
                let num = &t[cs[k].0..];
                let lead = num.bytes().take_while(u8::is_ascii_digit).count();
                out.nums.push((crate::build::norm_num(num), lead));
                out.text.push_str(&t[..cs[k].0]);
                out.text.push(' ');
                seg_has_text = true;
                continue;
            }
            out.text.push_str(raw);
            out.text.push(' ');
            seg_has_text = true;
        }
    }
    out
}

/// Cyrillic and Greek words in Latin letters, as people type them on a Latin keyboard. None when the word has
/// no such letters.
pub fn translit(w: &str) -> Option<String> {
    if w.is_ascii() {
        return None;
    }
    let mut out = String::with_capacity(w.len());
    let mut any = false;
    let mut chars = w.chars().peekable();
    while let Some(c) = chars.next() {
        // Greek pairs that are one sound
        let pair = match (c, chars.peek().copied()) {
            ('ο', Some('υ')) => Some("ou"),
            ('α', Some('υ')) => Some("av"),
            ('ε', Some('υ')) => Some("ev"),
            ('γ', Some('γ')) => Some("ng"),
            ('μ', Some('π')) => Some("b"),
            _ => None,
        };
        if let Some(p) = pair {
            chars.next();
            any = true;
            out.push_str(p);
            continue;
        }
        let t = match c {
            'а' => "a",
            'б' => "b",
            'в' => "v",
            'г' => "g",
            'д' => "d",
            'е' => "e",
            'ж' => "zh",
            'з' => "z",
            'и' => "i",
            'й' => "i",
            'к' => "k",
            'л' => "l",
            'м' => "m",
            'н' => "n",
            'о' => "o",
            'п' => "p",
            'р' => "r",
            'с' => "s",
            'т' => "t",
            'у' => "u",
            'ф' => "f",
            'х' => "kh",
            'ц' => "ts",
            'ч' => "ch",
            'ш' => "sh",
            'щ' => "shch",
            'ъ' => "",
            'ы' => "y",
            'ь' => "",
            'э' => "e",
            'ю' => "yu",
            'я' => "ya",
            'і' => "i",
            'ї' => "i",
            'є' => "ye",
            'ґ' => "g",
            'ў' => "u",
            'ј' => "j",
            'љ' => "lj",
            'њ' => "nj",
            'ћ' => "c",
            'ђ' => "dj",
            'џ' => "dz",
            'ѕ' => "dz",
            'ќ' => "k",
            'ѓ' => "g",
            'ә' => "a",
            'ғ' => "g",
            'қ' => "k",
            'ң' => "n",
            'ө' => "o",
            'ұ' => "u",
            'ү' => "u",
            'һ' => "h",
            'α' => "a",
            'β' => "v",
            'γ' => "g",
            'δ' => "d",
            'ε' => "e",
            'ζ' => "z",
            'η' => "i",
            'θ' => "th",
            'ι' => "i",
            'κ' => "k",
            'λ' => "l",
            'μ' => "m",
            'ν' => "n",
            'ξ' => "x",
            'ο' => "o",
            'π' => "p",
            'ρ' => "r",
            'σ' => "s",
            'τ' => "t",
            'υ' => "y",
            'φ' => "f",
            'χ' => "ch",
            'ψ' => "ps",
            'ω' => "o",
            _ => {
                out.push(c);
                continue;
            }
        };
        any = true;
        out.push_str(t);
    }
    if any && !out.is_empty() {
        Some(out)
    } else {
        None
    }
}

/// Kölner Phonetik (Postel 1969): German sounds as digits, so "Thalia" and "Dalia" are the same code.
pub fn koeln(word: &str) -> String {
    let s: Vec<u8> = word.bytes().filter(u8::is_ascii_lowercase).collect();
    let mut out: Vec<u8> = Vec::with_capacity(s.len() + 2);
    for i in 0..s.len() {
        let c = s[i];
        let p = if i > 0 { s[i - 1] } else { 0 };
        let n = if i + 1 < s.len() { s[i + 1] } else { 0 };
        let has = |set: &[u8], x: u8| x != 0 && set.contains(&x);
        match c {
            b'a' | b'e' | b'i' | b'j' | b'o' | b'u' | b'y' => out.push(b'0'),
            b'h' => {}
            b'b' => out.push(b'1'),
            b'p' => out.push(if n == b'h' { b'3' } else { b'1' }),
            b'd' | b't' => out.push(if has(b"csz", n) { b'8' } else { b'2' }),
            b'f' | b'v' | b'w' => out.push(b'3'),
            b'g' | b'k' | b'q' => out.push(b'4'),
            b'c' => out.push(if i == 0 {
                if has(b"ahkloqrux", n) {
                    b'4'
                } else {
                    b'8'
                }
            } else if has(b"sz", p) {
                b'8'
            } else if has(b"ahkoqux", n) {
                b'4'
            } else {
                b'8'
            }),
            b'x' => {
                if has(b"ckq", p) {
                    out.push(b'8')
                } else {
                    out.push(b'4');
                    out.push(b'8')
                }
            }
            b'l' => out.push(b'5'),
            b'm' | b'n' => out.push(b'6'),
            b'r' => out.push(b'7'),
            b's' | b'z' => out.push(b'8'),
            _ => {}
        }
    }
    let mut res = String::with_capacity(out.len());
    for (i, &d) in out.iter().enumerate() {
        if (i == 0 || out[i - 1] != d) && (i == 0 || d != b'0') {
            res.push(d as char);
        }
    }
    res
}

/// A stable 32-bit hash of a phonetic code (FNV-1a).
pub fn code_hash(code: &str) -> u32 {
    code.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193))
}

const SUFFIX_DE: &[&str] = &[
    "strasse",
    "gasse",
    "platz",
    "weg",
    "allee",
    "ring",
    "gurtel",
    "kai",
    "ufer",
    "markt",
    "berg",
    "hof",
    "bahnhof",
    "brucke",
    "steig",
    "zeile",
    "promenade",
    "park",
    "siedlung",
    "kirche",
    "graben",
    "steg",
    "stiege",
    "kogel",
    "damm",
    "chaussee",
];
const SUFFIX_NL: &[&str] = &["straat", "laan", "weg", "plein", "gracht", "kade", "dijk", "singel", "steeg"];

/// The last part of a compound street or place name: "mariahilferstrasse" is ("mariahilfer", "strasse").
pub fn split_suffix(w: &str, langs: u32) -> Option<(&str, &'static str)> {
    for (l, list) in [(DE, SUFFIX_DE), (NL, SUFFIX_NL)] {
        if langs & l == 0 {
            continue;
        }
        for s in list {
            if w.len() >= s.len() + 3 && w.ends_with(s) && w.is_char_boundary(w.len() - s.len()) {
                return Some((&w[..w.len() - s.len()], s));
            }
        }
    }
    None
}

/// The letters a word has, one bit each: a word missing more of the query's letters than the typos allowed
/// cannot be a match, and that takes one AND and one popcount to know.
pub fn mask(w: &str) -> u64 {
    let mut m = 0u64;
    for c in w.chars() {
        m |= match c {
            'a'..='z' => 1 << (c as u8 - b'a'),
            '0'..='9' => 1 << (26 + c as u8 - b'0'),
            c => 1 << (36 + (c as u32 % 28)),
        };
    }
    m
}

/// The pairs of neighbouring letters a word has, hashed onto 64 bits. One typo destroys at most three pairs, so
/// a word that lacks more of the query's pairs than that is no match; this sieve passes far fewer words than
/// the letters alone.
pub fn pairs(w: &str) -> u64 {
    let mut m = 0u64;
    let mut prev = None;
    for c in w.chars() {
        if let Some(p) = prev {
            let h = (p as u32).wrapping_mul(0x9E37_79B1) ^ (c as u32).wrapping_mul(0x85EB_CA6B);
            m |= 1 << ((h.wrapping_mul(0xC2B2_AE35) >> 26) & 63);
        }
        prev = Some(c);
    }
    m
}

/// Optimal string alignment distance (a swapped pair of letters is one typo), or None beyond `max`.
/// Works on the stack; words longer than 63 units are never close.
pub fn osa<T: Copy + PartialEq>(a: &[T], b: &[T], max: usize) -> Option<usize> {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) > max {
        return None;
    }
    if n == 0 || m == 0 {
        return (n.max(m) <= max).then_some(n.max(m));
    }
    const W: usize = 64;
    if m + 1 > W {
        return None;
    }
    let mut pp = [0usize; W];
    let mut p = [0usize; W];
    for (j, x) in p.iter_mut().enumerate().take(m + 1) {
        *x = j;
    }
    let mut c = [0usize; W];
    for i in 1..=n {
        c[0] = i;
        let mut row_min = c[0];
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (p[j] + 1).min(c[j - 1] + 1).min(p[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(pp[j - 2] + 1);
            }
            c[j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max {
            return None;
        }
        std::mem::swap(&mut pp, &mut p);
        std::mem::swap(&mut p, &mut c);
    }
    (p[m] <= max).then_some(p[m])
}

/// `osa` on two words: bytes when both are ASCII, characters otherwise.
pub fn word_distance(a: &str, b: &str, max: usize) -> Option<usize> {
    if a.is_ascii() && b.is_ascii() {
        return osa(a.as_bytes(), b.as_bytes(), max);
    }
    let mut x = [' '; 64];
    let mut y = [' '; 64];
    let (mut n, mut m) = (0, 0);
    for c in a.chars().take(64) {
        x[n] = c;
        n += 1;
    }
    for c in b.chars().take(64) {
        y[m] = c;
        m += 1;
    }
    osa(&x[..n], &y[..m], max)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_numbers() {
        let p = parse("Mariahilfer Straße 120, Wien");
        assert_eq!(p.nums, vec![("120".to_string(), 3)]);
        assert_eq!(words(&p.text, DE), vec!["mariahilfer", "strasse", "wien"]);
        let p = parse("国道266号, 熊本市");
        assert!(p.nums.is_empty());
        assert_eq!(words(&p.text, 0), vec!["国道", "266", "号", "熊本", "本市"]);
        let p = parse("丸の内１−９−１");
        assert_eq!(p.nums, vec![("191".to_string(), 1)]);
        assert_eq!(words(&p.text, 0), vec!["丸の", "の内"]);
        let p = parse("佐久市岩村田604番3号");
        assert_eq!(p.nums, vec![("6043".to_string(), 3)]);
        let p = parse("上小口一丁目3-54");
        assert_eq!(p.nums, vec![("354".to_string(), 1)]);
        assert_eq!(words(&p.text, 0), vec!["上小", "小口", "1", "丁目"]);
        let p = parse("US-101");
        assert_eq!(words(&p.text, EN), vec!["us", "101"]);
        assert_eq!(normalize_numbers("二十三番地"), "23");
        let p = parse("Sakuragaoka 3-chome");
        assert_eq!(words(&p.text, 0), vec!["sakuragaoka", "chome"]);
        assert_eq!(normalize_numbers("A23"), "A23");
        // spaced house-number letter suffixes ("12 a" -> "12a"), without merging across commas, abbreviations or postcodes
        let p = parse("Mariahilfer Straße 12 a, Wien");
        assert_eq!(p.nums, vec![("12a".to_string(), 2)]);
        assert_eq!(words(&p.text, DE), vec!["mariahilfer", "strasse", "wien"]);
        let p = parse("12 A Hauptstraße");
        assert_eq!(p.nums, vec![("12a".to_string(), 2)]);
        assert_eq!(words(&p.text, DE), vec!["hauptstrasse"]);
        let p = parse("Hauptstraße 12-14 b");
        assert_eq!(p.nums, vec![("1214b".to_string(), 2)]);
        let p = parse("Hauptstraße 12, a");
        assert_eq!(p.nums, vec![("12".to_string(), 2)]);
        assert_eq!(words(&p.text, DE), vec!["hauptstrasse", "a"]);
        let p = parse("1010 a");
        assert_eq!(p.nums, vec![("1010".to_string(), 4)]);
        assert_eq!(words(&p.text, DE), vec!["a"]);
        let p = parse("Hauptstraße 12 a. M.");
        assert_eq!(p.nums, vec![("12".to_string(), 2)]);
        assert_eq!(words(&p.text, DE), vec!["hauptstrasse", "a", "m"]);
        // cardinal directional prefixes after house numbers stay text ("350 N State St"), while trailing
        // house-number letters ("Hauptstraße 12 e", "12 e, Wien", "Hauptstraße 12 e Wien") still attach
        let p = parse("350 N State St Salt Lake City");
        assert_eq!(p.nums, vec![("350".to_string(), 3)]);
        assert_eq!(words(&p.text, EN), vec!["n", "state", "st", "salt", "lake", "city"]);
        let p = parse("Salt Lake City, 350 N State St");
        assert_eq!(p.nums, vec![("350".to_string(), 3)]);
        assert_eq!(words(&p.text, EN), vec!["salt", "lake", "city", "n", "state", "st"]);
        let p = parse("Salt Lake City 350 N State St");
        assert_eq!(p.nums, vec![("350".to_string(), 3)]);
        assert_eq!(words(&p.text, EN), vec!["salt", "lake", "city", "n", "state", "st"]);
        let p = parse("Hauptstraße 12 e");
        assert_eq!(p.nums, vec![("12e".to_string(), 2)]);
        let p = parse("Hauptstraße 12 e, Wien");
        assert_eq!(p.nums, vec![("12e".to_string(), 2)]);
        let p = parse("Hauptstraße 12 e Wien");
        assert_eq!(p.nums, vec![("12e".to_string(), 2)]);
        let p = parse("12 e, Wien");
        assert_eq!(p.nums, vec![("12e".to_string(), 2)]);
    }
    #[test]
    fn folds() {
        assert_eq!(fold("Mariahilfer Straße 12"), "mariahilfer strasse 12");
        assert_eq!(fold("  Café  Central!"), "cafe central");
        assert_eq!(fold("Maria-Theresien-Straße"), "maria theresien strasse");
        assert_eq!(fold("Łódź"), "lodz");
        assert_eq!(fold("Ærøskøbing"), "aeroskobing");
        assert_eq!(fold("Москва́"), "москва");
        assert_eq!(fold("Αθήνα"), "αθηνα");
        assert_eq!(fold("الْقَاهِرَة"), "القاهره");
        assert_eq!(fold("서울특별시"), "서울특별시");
        assert_eq!(fold("दिल्ली"), "दिल्ली");
    }
    #[test]
    fn german_rules() {
        assert_eq!(words("Mariahilfer Str. 12", DE), vec!["mariahilfer", "strasse", "12"]);
        assert_eq!(words("Schoenbrunn", DE), words("Schönbrunn", DE));
        assert_eq!(words("St. Pölten", DE), vec!["sankt", "polten"]);
        assert_eq!(words("Hauptstr", DE), vec!["hauptstrasse"]);
        assert_eq!(split_suffix("mariahilferstrasse", DE), Some(("mariahilfer", "strasse")));
        assert_eq!(split_suffix("mariahilferstrasse", EN), None);
    }
    #[test]
    fn english_rules() {
        assert_eq!(words("Baker Street", EN), vec!["baker", "st"]);
        assert_eq!(words("St. James's Square", EN), vec!["st", "james", "s", "sq"]);
        assert_eq!(prefix_alts("stree", EN), vec!["st"]);
        assert!(prefix_alts("northw", EN).contains(&"nw"));
        assert_eq!(directional_alt("n", EN), Some("north"));
        assert_eq!(directional_alt("north", EN), Some("n"));
        assert_eq!(directional_alt("nw", EN), Some("northwest"));
        assert_eq!(directional_alt("northwest", EN), Some("nw"));
        assert_eq!(directional_alt("n", DE), None);
        assert_eq!(words("Rue Saint-Honoré", 0), vec!["rue", "saint", "honore"]);
    }
    #[test]
    fn scripts_without_spaces() {
        assert_eq!(words("東京タワー", 0), vec!["東京", "京た", "たわ"]);
        assert_eq!(words("とうきょう　１２３", 0), words("トウキョウ 123", 0));
        assert_eq!(words("ｲﾍﾞﾝﾄﾊﾞｰ", 0), words("イベントバー", 0));
        assert_eq!(words("東北たﾞへﾞさ", 0), words("東北だべさ", 0));
        assert_eq!(fold("がっこう"), fold("かっこう"));
        assert_eq!(words("東", 0), vec!["東"]);
        assert_eq!(words("Tokyo 東京", 0), vec!["tokyo", "東京"]);
        assert_eq!(words("ถนนสุขุมวิท", 0).len(), 10);
        assert!(is_ngram_script('東'));
        assert!(is_ngram_script('ｱ'));
        assert!(!is_ngram_script('ö'));
        assert!(!is_ngram_script('а'));
    }
    #[test]
    fn transliterates() {
        assert_eq!(translit("москва").as_deref(), Some("moskva"));
        assert_eq!(translit("αθηνα").as_deref(), Some("athina"));
        assert_eq!(translit("ερμου").as_deref(), Some("ermou"));
        assert_eq!(translit("wien"), None);
    }
    #[test]
    fn koeln_codes() {
        assert_eq!(koeln("thalia"), koeln("dalia"));
        assert_eq!(koeln("weyringer"), koeln("weiringer"));
        assert_eq!(koeln("mullerludenscheidt"), "65752682");
    }
    #[test]
    fn distances() {
        assert_eq!(osa(b"salzbrug", b"salzburg", 1), Some(1));
        assert_eq!(osa(b"innsbruk", b"innsbruck", 1), Some(1));
        assert_eq!(osa(b"stefansplatz", b"stephansplatz", 2), Some(2));
        assert_eq!(osa(b"abc", b"xyz", 1), None);
        assert_eq!(word_distance("москва", "мосвка", 1), Some(1));
    }
}
