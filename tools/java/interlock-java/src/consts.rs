//! Java's compile-time constants: their arithmetic, and how they are written.

use std::{
    cmp::Ordering,
    fmt::{Debug, LowerExp},
};

#[derive(Debug, Clone, PartialEq)]
pub enum Const {
    Bool(bool),
    Byte(i8),
    Short(i16),
    Char(u16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    /// UTF-16, because Java strings can hold text that isn't valid Unicode.
    Str(Vec<u16>),
}

use Const::*;

impl Const {
    fn as_i64(&self) -> Option<i64> {
        Some(match self {
            Byte(v) => (*v).into(),
            Short(v) => (*v).into(),
            Char(v) => (*v).into(),
            Int(v) => (*v).into(),
            Long(v) => *v,
            _ => return None,
        })
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Float(v) => Some((*v).into()),
            Double(v) => Some(*v),
            _ => self.as_i64().map(|v| v as f64),
        }
    }

    fn as_f32(&self) -> Option<f32> {
        match self {
            Float(v) => Some(*v),
            Double(v) => Some(*v as f32),
            _ => self.as_i64().map(|v| v as f32),
        }
    }

    /// Converts to a type, given by its keyword, its class file descriptor, or `String`.
    pub fn convert(&self, to: &str) -> Option<Const> {
        // Floating point goes to int or long first, and narrower types from there.
        let long = || self.as_i64().or_else(|| self.as_f64().map(|v| v as i64));
        let int = || {
            self.as_i64()
                .map(|v| v as i32)
                .or_else(|| self.as_f64().map(|v| v as i32))
        };
        match (to, self) {
            ("boolean" | "Z", Bool(v)) => Some(Bool(*v)),
            ("boolean" | "Z", Int(v)) => Some(Bool(*v != 0)),
            ("String" | "Ljava/lang/String;", Str(_)) => Some(self.clone()),
            ("byte" | "B", _) => Some(Byte(int()? as i8)),
            ("short" | "S", _) => Some(Short(int()? as i16)),
            ("char" | "C", _) => Some(Char(int()? as u16)),
            ("int" | "I", _) => Some(Int(int()?)),
            ("long" | "J", _) => Some(Long(long()?)),
            ("float" | "F", _) => self.as_f32().map(Float),
            ("double" | "D", _) => self.as_f64().map(Double),
            _ => None,
        }
    }

    pub fn unary(&self, operator: &str) -> Option<Const> {
        if let Bool(v) = self {
            return (operator == "!").then_some(Bool(!v));
        }
        let promoted = match self {
            Long(_) | Float(_) | Double(_) => self.clone(),
            _ => self.convert("int")?,
        };
        Some(match (operator, promoted) {
            ("+", value) => value,
            ("-", Int(v)) => Int(v.wrapping_neg()),
            ("-", Long(v)) => Long(v.wrapping_neg()),
            ("-", Float(v)) => Float(-v),
            ("-", Double(v)) => Double(-v),
            ("~", Int(v)) => Int(!v),
            ("~", Long(v)) => Long(!v),
            _ => return None,
        })
    }

    pub fn binary(&self, operator: &str, other: &Const) -> Option<Const> {
        match (self, other) {
            (Str(a), Str(b)) if operator != "+" => {
                // Constant strings are interned, so == compares their text.
                return match operator {
                    "==" => Some(Bool(a == b)),
                    "!=" => Some(Bool(a != b)),
                    _ => None,
                };
            }
            (Str(_), _) | (_, Str(_)) => {
                return (operator == "+").then(|| Str([self.text(), other.text()].concat()));
            }
            (Bool(a), Bool(b)) => {
                return Some(Bool(match operator {
                    "&&" | "&" => a & b,
                    "||" | "|" => a | b,
                    "^" | "!=" => a ^ b,
                    "==" => a == b,
                    _ => return None,
                }));
            }
            _ => {}
        }
        if matches!(operator, "<<" | ">>" | ">>>") {
            let by = other.as_i64()?;
            return Some(match self {
                Long(v) => Long(match operator {
                    "<<" => v << (by & 63),
                    ">>" => v >> (by & 63),
                    _ => ((*v as u64) >> (by & 63)) as i64,
                }),
                _ => {
                    let v = self.as_i64()? as i32;
                    Int(match operator {
                        "<<" => v << (by & 31),
                        ">>" => v >> (by & 31),
                        _ => ((v as u32) >> (by & 31)) as i32,
                    })
                }
            });
        }
        if matches!(self, Double(_)) || matches!(other, Double(_)) {
            let (a, b) = (self.as_f64()?, other.as_f64()?);
            return compare(operator, a.partial_cmp(&b)).or(Some(Double(match operator {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" => a / b,
                "%" => a % b,
                _ => return None,
            })));
        }
        if matches!(self, Float(_)) || matches!(other, Float(_)) {
            let (a, b) = (self.as_f32()?, other.as_f32()?);
            return compare(operator, a.partial_cmp(&b)).or(Some(Float(match operator {
                "+" => a + b,
                "-" => a - b,
                "*" => a * b,
                "/" => a / b,
                "%" => a % b,
                _ => return None,
            })));
        }
        let (a, b) = (self.as_i64()?, other.as_i64()?);
        if let Some(result) = compare(operator, a.partial_cmp(&b)) {
            return Some(result);
        }
        if matches!(operator, "/" | "%") && b == 0 {
            return None;
        }
        let result = match operator {
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            "*" => a.wrapping_mul(b),
            "/" => a.wrapping_div(b),
            "%" => a.wrapping_rem(b),
            "&" => a & b,
            "|" => a | b,
            "^" => a ^ b,
            _ => return None,
        };
        // Truncating the 64-bit result gives the same answer as 32-bit arithmetic.
        let long = matches!(self, Long(_)) || matches!(other, Long(_));
        Some(if long {
            Long(result)
        } else {
            Int(result as i32)
        })
    }

    /// The text this becomes when added to a string.
    fn text(&self) -> Vec<u16> {
        let text = match self {
            Str(v) => return v.clone(),
            Char(v) => return vec![*v],
            Bool(v) => v.to_string(),
            Float(v) if v.is_nan() || v.is_infinite() => special((*v).into()).to_owned(),
            Double(v) if v.is_nan() || v.is_infinite() => special(*v).to_owned(),
            Float(v) => decimal((*v).into(), v, v),
            Double(v) => decimal(*v, v, v),
            _ => self.as_i64().expect("an integer").to_string(),
        };
        text.encode_utf16().collect()
    }

    /// The value as a Java literal or expression.
    pub fn literal(&self) -> String {
        let plain = || String::from_utf16_lossy(&self.text());
        match self {
            Char(v) => format!("'{}'", escape(&[*v], '\'')),
            Str(v) => format!("\"{}\"", escape(v, '"')),
            Long(_) => plain() + "L",
            Float(v) if v.is_nan() => "0.0f / 0.0f".into(),
            Float(v) if v.is_infinite() => format!("{}1.0f / 0.0f", sign(*v < 0.0)),
            Float(_) => plain() + "f",
            Double(v) if v.is_nan() => "0.0 / 0.0".into(),
            Double(v) if v.is_infinite() => format!("{}1.0 / 0.0", sign(*v < 0.0)),
            _ => plain(),
        }
    }
}

fn sign(negative: bool) -> &'static str {
    if negative { "-" } else { "" }
}

fn special(value: f64) -> &'static str {
    match value {
        v if v.is_nan() => "NaN",
        v if v > 0.0 => "Infinity",
        _ => "-Infinity",
    }
}

fn compare(operator: &str, order: Option<Ordering>) -> Option<Const> {
    Some(Bool(match operator {
        "==" => order == Some(Ordering::Equal),
        "!=" => order != Some(Ordering::Equal),
        "<" => order == Some(Ordering::Less),
        ">" => order == Some(Ordering::Greater),
        "<=" => matches!(order, Some(Ordering::Less | Ordering::Equal)),
        ">=" => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
        _ => return None,
    }))
}

/// Writes a number the way `Double.toString` and `Float.toString` do.
fn decimal(size: f64, plain: &impl Debug, scientific: &impl LowerExp) -> String {
    let size = size.abs();
    if size == 0.0 || (1e-3..1e7).contains(&size) {
        return format!("{plain:?}");
    }
    let shortest = format!("{scientific:e}");
    // Java always writes at least two digits, and picks the closest two.
    let text = if shortest.contains('.') {
        shortest
    } else {
        format!("{scientific:.1e}")
    };
    text.replace('e', "E")
}

fn escape(units: &[u16], quote: char) -> String {
    let mut out = String::new();
    for c in char::decode_utf16(units.iter().copied()) {
        match c {
            Ok('\n') => out.push_str("\\n"),
            Ok('\r') => out.push_str("\\r"),
            Ok('\t') => out.push_str("\\t"),
            Ok('\u{8}') => out.push_str("\\b"),
            Ok('\u{c}') => out.push_str("\\f"),
            Ok('\\') => out.push_str("\\\\"),
            Ok(c) if c == quote => out.extend(['\\', c]),
            Ok(c) if invisible(c) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            Ok(c) => out.push(c),
            Err(e) => out.push_str(&format!("\\u{:04x}", e.unpaired_surrogate())),
        }
    }
    out
}

/// Characters that a reviewer couldn't see, or that would reorder the text around them.
fn invisible(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff0}'..='\u{ffff}')
}

/// Parses a literal from source code.
pub fn parse_literal(kind: &str, text: &str) -> Option<Const> {
    match kind {
        "true" => return Some(Bool(true)),
        "false" => return Some(Bool(false)),
        "character_literal" => {
            let units = unescape(text.strip_prefix('\'')?.strip_suffix('\'')?)?;
            return (units.len() == 1).then(|| Char(units[0]));
        }
        "string_literal" => {
            if let Some(block) = text.strip_prefix("\"\"\"") {
                return unescape(&strip_indent(block.strip_suffix("\"\"\"")?)).map(Str);
            }
            return unescape(text.strip_prefix('"')?.strip_suffix('"')?).map(Str);
        }
        _ => {}
    }
    let text = text.replace('_', "").to_lowercase();
    if kind == "decimal_floating_point_literal" {
        return match text.strip_suffix('f') {
            Some(text) => text.parse().ok().map(Float),
            None => text.trim_end_matches('d').parse().ok().map(Double),
        };
    }
    if kind == "hex_floating_point_literal" {
        let (digits, exponent) = text.strip_prefix("0x")?.split_once('p')?;
        let float = exponent.ends_with('f');
        let exponent: i32 = exponent.trim_end_matches(['f', 'd']).parse().ok()?;
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let mantissa = u64::from_str_radix(&format!("{whole}{fraction}"), 16).ok()?;
        // Two steps, so that the smallest values don't round to zero on the way.
        let exponent = exponent - 4 * fraction.len() as i32;
        let half = exponent / 2;
        let value = mantissa as f64 * 2f64.powi(half) * 2f64.powi(exponent - half);
        return Some(if float {
            Float(value as f32)
        } else {
            Double(value)
        });
    }
    let (digits, long) = match text.strip_suffix('l') {
        Some(digits) => (digits, true),
        None => (text.as_str(), false),
    };
    let (digits, radix) = match kind {
        "hex_integer_literal" => (digits.strip_prefix("0x")?, 16),
        "binary_integer_literal" => (digits.strip_prefix("0b")?, 2),
        "octal_integer_literal" => (digits, 8),
        "decimal_integer_literal" => (digits, 10),
        _ => return None,
    };
    let value = u64::from_str_radix(digits, radix).ok()?;
    // 2147483648 is only legal after a minus sign, and wraps to the right value there.
    if long {
        Some(Long(value as i64))
    } else {
        u32::try_from(value).ok().map(|v| Int(v as i32))
    }
}

fn unescape(text: &str) -> Option<Vec<u16>> {
    let mut units = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            continue;
        }
        units.push(match chars.next()? {
            'b' => 8,
            't' => 9,
            'n' => 10,
            'f' => 12,
            'r' => 13,
            's' => 32,
            '\n' => continue,
            'u' => {
                while chars.next_if_eq(&'u').is_some() {}
                let digits: String = chars.by_ref().take(4).collect();
                u16::from_str_radix(&digits, 16).ok()?
            }
            first @ '0'..='7' => {
                let mut value = first as u16 - 48;
                let more = if first <= '3' { 2 } else { 1 };
                for _ in 0..more {
                    let Some(digit) = chars.next_if(|c| ('0'..='7').contains(c)) else {
                        break;
                    };
                    value = value * 8 + digit as u16 - 48;
                }
                value
            }
            c @ ('"' | '\'' | '\\') => c as u16,
            _ => return None,
        });
    }
    Some(units)
}

/// Removes the shared indentation from a text block, as `javac` does.
fn strip_indent(block: &str) -> String {
    let block = block.replace("\r\n", "\n");
    let body = block.split_once('\n').map_or("", |(_, body)| body);
    let lines: Vec<&str> = body.split('\n').collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let last = lines.len() - 1;
    let shared = lines
        .iter()
        .enumerate()
        .filter(|(i, line)| *i == last || !line.trim().is_empty())
        .map(|(_, line)| indent(line))
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = lines
        .iter()
        .map(|line| line.get(shared..).unwrap_or("").trim_end())
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(kind: &str, text: &str) -> String {
        parse_literal(kind, text).expect("a constant").literal()
    }

    #[test]
    fn literals() {
        assert_eq!(literal("hex_integer_literal", "0xFFFF_FFFF"), "-1");
        assert_eq!(literal("octal_integer_literal", "017"), "15");
        assert_eq!(literal("binary_integer_literal", "0b101L"), "5L");
        assert_eq!(literal("decimal_floating_point_literal", "1e10"), "1.0E10");
        assert_eq!(literal("decimal_floating_point_literal", ".5f"), "0.5f");
        assert_eq!(literal("hex_floating_point_literal", "0x1.8p1"), "3.0");
        assert_eq!(
            literal("hex_floating_point_literal", "0x0.0000000000001P-1022"),
            "4.9E-324"
        );
        assert_eq!(literal("character_literal", r"'\''"), r"'\''");
        assert_eq!(literal("character_literal", r"'\u00e9'"), "'é'");
        assert_eq!(literal("string_literal", r#""a\tb\0""#), r#""a\tb\u0000""#);
        assert_eq!(
            literal("string_literal", "\"\"\"\n    a\n      b\n    \"\"\""),
            r#""a\n  b\n""#
        );
    }

    #[test]
    fn arithmetic() {
        let max = Int(i32::MAX);
        assert_eq!(max.binary("+", &Int(1)), Some(Int(i32::MIN)));
        assert_eq!(max.binary("+", &Long(1)), Some(Long(1 << 31)));
        assert_eq!(Int(1).binary("<<", &Int(33)), Some(Int(2)));
        assert_eq!(Int(-1).binary(">>>", &Int(28)), Some(Int(15)));
        assert_eq!(Char(97).binary("+", &Int(1)), Some(Int(98)));
        assert_eq!(Int(1).binary("/", &Int(0)), None);
        assert_eq!(Int(300).convert("byte"), Some(Byte(44)));
        assert_eq!(Double(1e20).convert("int"), Some(Int(i32::MAX)));
        let text = Str(vec![120]).binary("+", &Double(100.0)).unwrap();
        assert_eq!(text.literal(), r#""x100.0""#);
    }
}
