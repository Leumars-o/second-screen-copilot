//! Words as the speech-to-text engines and the script both reduce to them: lowercase, no
//! punctuation, numbers spelled out ("1,200" → "one thousand two hundred", "6.0" → "six point
//! zero"), "%" → "percent", "&" → "and", letter/digit runs split ("3.0m" → "three point zero m").

/// The normalized words of one written word (may be none, or several).
pub fn words(word: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = word.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            // A number: digits with inner "," or "." followed by a digit.
            let mut s = String::new();
            while i < chars.len() {
                let d = chars[i];
                let inner = (d == ',' || d == '.') && chars.get(i + 1).is_some_and(char::is_ascii_digit);
                if d.is_ascii_digit() || inner {
                    s.push(d);
                } else {
                    break;
                }
                i += 1;
            }
            number(&s, &mut out);
        } else if c.is_alphanumeric() {
            let mut s = String::new();
            while i < chars.len()
                && (chars[i].is_alphanumeric() && !chars[i].is_ascii_digit() || is_apostrophe(chars[i]))
            {
                if !is_apostrophe(chars[i]) {
                    s.extend(chars[i].to_lowercase());
                }
                i += 1;
            }
            if !s.is_empty() {
                out.push(s);
            }
        } else {
            match c {
                '%' => out.push("percent".into()),
                '&' => out.push("and".into()),
                _ => {}
            }
            i += 1;
        }
    }
    out
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '’' | 'ʼ')
}

/// "1,200" → one thousand two hundred; "6.0" → six point zero; "2025" → two thousand twenty five.
fn number(s: &str, out: &mut Vec<String>) {
    let s = s.replace(',', "");
    let (int, frac) = match s.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (s, None),
    };
    match int.parse::<u64>() {
        Ok(n) if n < 1_000_000_000_000 => int_words(n, out),
        _ => out.extend(int.chars().filter_map(|d| d.to_digit(10)).map(|d| ONES[d as usize].to_string())),
    }
    if let Some(f) = frac {
        out.push("point".into());
        out.extend(f.chars().filter_map(|d| d.to_digit(10)).map(|d| ONES[d as usize].to_string()));
    }
}

const ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

fn int_words(n: u64, out: &mut Vec<String>) {
    if n < 20 {
        out.push(ONES[n as usize].into());
        return;
    }
    for (scale, name) in [(1_000_000_000, "billion"), (1_000_000, "million"), (1_000, "thousand")] {
        if n >= scale {
            int_words(n / scale, out);
            out.push(name.into());
            if !n.is_multiple_of(scale) {
                int_words(n % scale, out);
            }
            return;
        }
    }
    if n >= 100 {
        out.push(ONES[(n / 100) as usize].into());
        out.push("hundred".into());
        if !n.is_multiple_of(100) {
            int_words(n % 100, out);
        }
        return;
    }
    out.push(TENS[(n / 10) as usize].into());
    if !n.is_multiple_of(10) {
        out.push(ONES[(n % 10) as usize].into());
    }
}

/// A rough stem: plural and tense endings off, for "metre"/"metres", "check"/"checked".
fn stem(w: &str) -> &str {
    for suf in ["ing", "ed", "es", "s"] {
        if w.len() > suf.len() + 3
            && let Some(s) = w.strip_suffix(suf)
        {
            return s;
        }
    }
    w
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let sub = prev[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// How alike two normalized words are: 1 same, 0.8 same stem, 0.6 one or two letters off (for
/// longer words; misheard names and spellings), 0 otherwise.
pub fn sim(a: &str, b: &str) -> f32 {
    if a == b {
        return 1.0;
    }
    if a.len() <= 2 || b.len() <= 2 {
        return 0.0;
    }
    if stem(a) == stem(b) {
        return 0.8;
    }
    let longest = a.chars().count().max(b.chars().count());
    let allowed = if longest >= 8 {
        2
    } else if longest >= 4 {
        1
    } else {
        0
    };
    if allowed > 0 && a.chars().count().abs_diff(b.chars().count()) <= allowed && edit_distance(a, b) <= allowed {
        return 0.6;
    }
    0.0
}

/// Words people say that are not in a script.
pub fn is_filler(w: &str) -> bool {
    matches!(w, "um" | "uh" | "erm" | "er" | "ah" | "hmm" | "mm" | "uhm" | "eh")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().flat_map(words).collect()
    }

    #[test]
    fn normalizes_like_speech() {
        assert_eq!(
            w("\"I'm designing a 6-by-6-metre booth.\""),
            ["im", "designing", "a", "six", "by", "six", "metre", "booth"]
        );
        assert_eq!(w("1,200mm"), ["one", "thousand", "two", "hundred", "mm"]);
        assert_eq!(w("6.0 by 6.0"), ["six", "point", "zero", "by", "six", "point", "zero"]);
        assert_eq!(w("2025, ~11%"), ["two", "thousand", "twenty", "five", "eleven", "percent"]);
        assert_eq!(w("B-14 — R&D"), ["b", "fourteen", "r", "and", "d"]);
        assert_eq!(w("That’s Lagos"), ["thats", "lagos"]);
        assert_eq!(w("101 3,000,017"), ["one", "hundred", "one", "three", "million", "seventeen"]);
    }

    #[test]
    fn similarity() {
        assert_eq!(sim("metre", "metre"), 1.0);
        assert_eq!(sim("metres", "metre"), 0.6); // one letter
        assert_eq!(sim("checked", "check"), 0.8);
        assert_eq!(sim("checking", "checked"), 0.8);
        assert_eq!(sim("novapay", "novopay"), 0.6);
        assert_eq!(sim("a", "i"), 0.0);
        assert_eq!(sim("the", "she"), 0.0);
    }
}
