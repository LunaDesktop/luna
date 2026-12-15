//! Quick actions for the Luna launcher: calculator, URLs and web search.
//!
//! These providers are pure functions so the launcher can call them on every
//! keystroke and tests do not need a desktop session.
//!
//! Szybkie akcje launchera Luny: kalkulator, adresy URL i wyszukiwarka sieciowa.
//! Czyste funkcje — launcher może wołać je przy każdym klawiszu, a testy nie
//! potrzebują sesji graficznej.

/// A non-application result offered above the app list.
///
/// Wynik inny niż aplikacja, pokazywany nad listą aplikacji.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAction {
    /// A completed arithmetic expression.
    ///
    /// Obliczone wyrażenie arytmetyczne.
    Calculator { expression: String, result: String },
    /// A website address to open.
    ///
    /// Adres strony do otwarcia.
    OpenUrl { url: String },
    /// A web search for the typed phrase.
    ///
    /// Wyszukiwanie wpisanej frazy w sieci.
    SearchWeb { query: String, url: String },
}

/// Returns the calculator or URL action for a query, if any.
///
/// Zwraca akcję kalkulatora lub adresu URL dla zapytania, jeśli pasuje.
pub fn detect(query: &str) -> Option<QuickAction> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    if let Some(result) = evaluate(query) {
        return Some(QuickAction::Calculator {
            expression: query.to_owned(),
            result,
        });
    }
    as_url(query).map(|url| QuickAction::OpenUrl { url })
}

/// Returns a web-search action for a text query that is neither a URL nor math.
///
/// Zwraca akcję wyszukiwania w sieci dla tekstu, który nie jest adresem ani
/// działaniem matematycznym.
pub fn web_search(query: &str) -> Option<QuickAction> {
    let query = query.trim();
    if query.is_empty() || as_url(query).is_some() || evaluate(query).is_some() {
        return None;
    }
    if !query.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    Some(QuickAction::SearchWeb {
        query: query.to_owned(),
        url: web_search_url(query),
    })
}

/// Evaluates a simple arithmetic expression and formats the result.
///
/// Oblicza proste wyrażenie arytmetyczne i formatuje wynik. Obsługuje
/// `+ - * / % ^`, nawiasy, liczby dziesiętne i unarny minus.
pub fn evaluate(input: &str) -> Option<String> {
    let expression = normalize(input);
    if expression.len() < 3 {
        return None;
    }
    // Require an operator so a plain number stays an app/file query.
    //
    // Wymagamy operatora, żeby sama liczba pozostała zapytaniem o aplikację/plik.
    if !expression
        .chars()
        .any(|c| matches!(c, '+' | '-' | '*' | '/' | '%' | '^'))
    {
        return None;
    }
    if !expression.chars().all(|c| {
        c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')')
    }) {
        return None;
    }
    let mut parser = Parser {
        bytes: expression.as_bytes(),
        pos: 0,
    };
    let value = parser.expression()?;
    if parser.pos != parser.bytes.len() || !value.is_finite() {
        return None;
    }
    Some(format_number(value))
}

fn normalize(input: &str) -> String {
    input
        .trim()
        .chars()
        .filter_map(|c| match c {
            ',' => Some('.'),
            '×' => Some('*'),
            '÷' => Some('/'),
            '−' | '–' => Some('-'),
            c if c.is_whitespace() => None,
            c => Some(c),
        })
        .collect()
}

fn format_number(value: f64) -> String {
    let rounded = value.round();
    if (value - rounded).abs() < 1e-9 {
        format!("{rounded:.0}")
    } else {
        let text = format!("{value:.6}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Recursive-descent parser for the tiny arithmetic grammar.
///
/// Parser rekurencyjny dla mikrogramatyki arytmetycznej.
struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expression(&mut self) -> Option<f64> {
        let mut value = self.term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    value += self.term()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    value -= self.term()?;
                }
                _ => return Some(value),
            }
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut value = self.power()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    value *= self.power()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let divisor = self.power()?;
                    value /= divisor;
                }
                Some(b'%') => {
                    self.pos += 1;
                    let divisor = self.power()?;
                    value %= divisor;
                }
                _ => return Some(value),
            }
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.eat(b'^') {
            let exponent = self.power()?;
            Some(base.powf(exponent))
        } else {
            Some(base)
        }
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.unary()
            }
            Some(b'-') => {
                self.pos += 1;
                self.unary().map(|value| -value)
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> Option<f64> {
        if self.eat(b'(') {
            let value = self.expression()?;
            return self.eat(b')').then_some(value);
        }
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == b'.') {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()?
            .parse()
            .ok()
    }
}

/// Returns a normalized URL when the query looks like a website address.
///
/// Zwraca znormalizowany URL, gdy zapytanie wygląda jak adres strony.
pub fn as_url(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(text.to_owned());
    }
    if lower.starts_with("localhost") || lower.starts_with("127.0.0.1") {
        return Some(format!("http://{text}"));
    }

    let host = text
        .split('/')
        .next()
        .unwrap_or(text)
        .split(':')
        .next()
        .unwrap_or(text);
    let mut labels = host.split('.');
    let first = labels.next()?;
    let last = labels.next_back()?;
    if first.is_empty() || last.len() < 2 {
        return None;
    }
    if !last.chars().all(|c| c.is_ascii_alphabetic()) {
        // Rejects "2.5" and version numbers.
        //
        // Odrzuca „2.5” i numery wersji.
        return None;
    }
    if !first
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    Some(format!("https://{text}"))
}

/// Search engine used for free-text queries (privacy-friendly default).
///
/// Wyszukiwarka dla dowolnego tekstu (domyślnie przyjazna prywatności).
pub fn web_search_url(query: &str) -> String {
    format!("https://duckduckgo.com/?q={}", encode_query(query))
}

/// Percent-encodes a query for a URL (`+` for spaces).
///
/// Koduje zapytanie do URL (spacje jako `+`).
pub fn encode_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for byte in query.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator_handles_precedence_and_parens() {
        assert_eq!(evaluate("2+2").as_deref(), Some("4"));
        assert_eq!(evaluate("2+3*4").as_deref(), Some("14"));
        assert_eq!(evaluate("(2+3)*4").as_deref(), Some("20"));
        assert_eq!(evaluate("10 / 4").as_deref(), Some("2.5"));
        assert_eq!(evaluate("2^10").as_deref(), Some("1024"));
        assert_eq!(evaluate("-3 + 5").as_deref(), Some("2"));
        assert_eq!(evaluate("10 % 3").as_deref(), Some("1"));
        assert_eq!(evaluate("1,5 + 2,5").as_deref(), Some("4"));
        assert_eq!(evaluate("6 × 7").as_deref(), Some("42"));
        assert_eq!(evaluate("8 ÷ 2").as_deref(), Some("4"));
    }

    #[test]
    fn plain_numbers_and_text_are_not_calculator_results() {
        assert_eq!(evaluate("2024"), None);
        assert_eq!(evaluate("firefox"), None);
        assert_eq!(evaluate("2 + x"), None);
        assert_eq!(evaluate("(2+3"), None);
        assert_eq!(evaluate("2//3"), None);
    }

    #[test]
    fn urls_are_recognized_and_normalized() {
        assert_eq!(
            as_url("https://example.com/a?b=1").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(
            as_url("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            as_url("sub.example.co.uk/path").as_deref(),
            Some("https://sub.example.co.uk/path")
        );
        assert_eq!(
            as_url("localhost:8080").as_deref(),
            Some("http://localhost:8080")
        );
        assert_eq!(as_url("2.5"), None);
        assert_eq!(as_url("two words"), None);
        assert_eq!(as_url("firefox"), None);
    }

    #[test]
    fn web_search_encodes_spaces_and_unicode() {
        assert_eq!(
            web_search_url("luna desktop"),
            "https://duckduckgo.com/?q=luna+desktop"
        );
        assert_eq!(
            web_search_url("ąćę"),
            "https://duckduckgo.com/?q=%C4%85%C4%87%C4%99"
        );
    }

    #[test]
    fn detect_prefers_math_then_url() {
        assert!(matches!(
            detect("2+2"),
            Some(QuickAction::Calculator { result, .. }) if result == "4"
        ));
        assert!(matches!(
            detect("example.com"),
            Some(QuickAction::OpenUrl { .. })
        ));
        assert!(detect("firefox").is_none());
        assert!(matches!(
            web_search("firefox"),
            Some(QuickAction::SearchWeb { .. })
        ));
        assert!(web_search("example.com").is_none());
    }
}
