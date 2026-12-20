//! [`CalculatorTool`] — Arithmetic expression evaluator.
//!
//! # Expression evaluator
//!
//! Hand-written recursive-descent parser supporting the following
//! operations (in order of increasing precedence):
//!
//! | Precedence | Operators | Associativity |
//! |---|---|---|
//! | 1 (lowest) | `+` `-` | Left |
//! | 2 | `*` `/` | Left |
//! | 3 (prefix) | `+` `-` | Right (unary) |
//! | - | `( )` | Grouping |
//!
//! Grammar:
//! ```text
//! expr   → term (('+' | '-') term)*
//! term   → unary (('*' | '/') unary)*
//! unary  → ('+' | '-') unary | primary
//! primary → NUMBER | '(' expr ')'
//! ```
//!
//! # Design choice
//!
//! Hand-written parser instead of pulling in a crate like `meval`:
//! - Zero extra dependencies
//! - Demonstrates the classic recursive-descent pattern (teaching purpose)
//! - For a teaching project, ~100 lines of parser is more valuable
//!   than an opaque crate

use schemars::JsonSchema;
use serde::Deserialize;

use agent_oxide::tools::{ProgressStream, ToolError, tool};

// ── CalculatorTool ────────────────────────────────────────────────────────────

/// Arguments for the calculator tool.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalculatorArgs {
    /// A mathematical expression using +, -, *, /, parentheses, and decimal numbers.
    #[schemars(
        description = "A mathematical expression using +, -, *, /, parentheses, and decimal numbers. Examples: '2 + 3 * 4', '(100 - 20) / 4', '-5 + 3.14 * 2'. No functions, no variables, no exponentiation."
    )]
    pub expression: String,
}

/// Safely evaluate a mathematical expression.
///
/// # Example input
///
/// ```json
/// {"expression": "2 + 3 * (4 - 1)"}
/// ```
///
/// # Errors
///
/// - Division by zero → [`ToolError::Execution`]
/// - Illegal characters (e.g. `^`) → [`ToolError::Execution`]
/// - Missing `expression` field → [`ToolError::InvalidArgs`]
#[tool(
    name = "calculator",
    description = "Evaluate a mathematical expression and return the numeric result. Supports \
         standard arithmetic with correct operator precedence.\n\n\
         Supported operators: + (addition), - (subtraction), * (multiplication), \
         / (division), () (grouping), unary + and - (e.g. -5 + 3).\n\
         Supported numbers: integers and decimals (e.g. 42, 3.14, -0.5).\n\
         NOT supported: ^ (exponentiation, use repeated multiplication), % (modulo), \
         sqrt/sin/cos/log (no functions), hex/binary/octal literals, variables.\n\n\
         Example expressions:\n\
         - `2 + 3 * 4` → 14 (multiplication before addition)\n\
         - `(100 - 20) / 4` → 20 (parentheses first)\n\
         - `-5 + 3.14 * 2` → 1.28 (unary minus + decimal)\n\n\
         When NOT to use: complex math beyond basic arithmetic, unit conversions \
         requiring lookup tables, statistical analysis (use shell + a script).",
    args = CalculatorArgs
)]
pub struct CalculatorTool;

impl CalculatorTool {
    fn execute_stream(
        &self,
        args: CalculatorArgs,
        _ctx: &agent_oxide::ToolContext,
    ) -> Result<ProgressStream, ToolError> {
        let result = ExprEvaluator::evaluate(&args.expression).map_err(|e| {
            tracing::warn!(position = e.position, "Failed to evaluate expression");
            ToolError::Execution(format!("at position {}: {e}", e.position.unwrap_or(0)))
        })?;

        // Strip trailing ".0" for integer results
        let output = if result == result.trunc() && result.is_finite() {
            format!("{}", result as i64)
        } else {
            format!("{result}")
        };

        Ok(ProgressStream::done(output))
    }
}

// ── Expression evaluator ──────────────────────────────────────────────────────

/// Parse error information.
#[derive(Debug, Clone, PartialEq)]
struct ParseError {
    message: String,
    position: Option<usize>,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

// ── Token ─────────────────────────────────────────────────────────────────────

/// Lexical token.
#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
}

// ── Lexer ─────────────────────────────────────────────────────────────────────

/// Lexer: tokenizes a string into a stream of [`Token`]s.
///
/// Skips whitespace, maps operators to Tokens, parses number literals as `f64`.
struct Lexer {
    chars: Vec<char>,
    pos: usize,
}

impl Lexer {
    fn new(input: &str) -> Self {
        Self {
            chars: input.chars().collect(),
            pos: 0,
        }
    }

    /// Current character position (for error reporting).
    fn current_pos(&self) -> usize {
        self.pos
    }

    /// Consumes and returns the next token. Returns `None` at end of input.
    fn next_token(&mut self) -> Option<Token> {
        self.skip_whitespace();

        let ch = self.peek()?;

        Some(match ch {
            '+' => {
                self.pos += 1;
                Token::Plus
            }
            '-' => {
                self.pos += 1;
                Token::Minus
            }
            '*' => {
                self.pos += 1;
                Token::Star
            }
            '/' => {
                self.pos += 1;
                Token::Slash
            }
            '(' => {
                self.pos += 1;
                Token::LParen
            }
            ')' => {
                self.pos += 1;
                Token::RParen
            }
            c if c.is_ascii_digit() || c == '.' => self.read_number(),
            _ => {
                // Illegal character — don't advance position; let evaluate()'s trailing check catch it
                return None;
            }
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn read_number(&mut self) -> Token {
        let start = self.pos;
        let mut dot_seen = self.chars[self.pos] == '.';
        self.pos += 1;

        while self.pos < self.chars.len() {
            let c = self.chars[self.pos];
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == '.' && !dot_seen {
                dot_seen = true;
                self.pos += 1;
            } else {
                break;
            }
        }

        let num_str: String = self.chars[start..self.pos].iter().collect();

        // Reject malformed numbers: "." alone, or numbers with multiple dots like "1..5"
        if num_str == "." {
            return Token::Number(f64::NAN);
        }
        if num_str.matches('.').count() > 1 {
            return Token::Number(f64::NAN);
        }

        let num = num_str.parse::<f64>().unwrap_or(f64::NAN);
        Token::Number(num)
    }
}

// ── Parser ────────────────────────────────────────────────────────────────────

/// Recursive-descent parser.
///
/// Holds a [`Lexer`] and a lookahead token;
/// consumes tokens via `advance()` and loads the next one.
struct Parser {
    lexer: Lexer,
    lookahead: Option<Token>,
    /// Position of the current token in the input, for error reporting.
    token_pos: usize,
}

impl Parser {
    fn new(input: &str) -> Self {
        let mut lexer = Lexer::new(input);
        let token_pos = lexer.current_pos();
        let lookahead = lexer.next_token();
        Self {
            lexer,
            lookahead,
            token_pos,
        }
    }

    fn evaluate(input: &str) -> Result<f64, ParseError> {
        let mut parser = Self::new(input);
        let result = parser.parse_expr()?;

        // Check 1: no unconsumed legal tokens should remain
        if parser.lookahead.is_some() {
            return Err(ParseError {
                message: "unexpected token after expression".into(),
                position: Some(parser.token_pos),
            });
        }

        // Check 2: all input characters should be consumed (after skipping trailing whitespace)
        parser.lexer.skip_whitespace();
        if parser.lexer.current_pos() < parser.lexer.chars.len() {
            return Err(ParseError {
                message: "unexpected character after expression".into(),
                position: Some(parser.lexer.current_pos()),
            });
        }

        Ok(result)
    }

    /// Check if the current token matches; if so, consume it.
    fn eat(&mut self, expected: Token) -> bool {
        if self.lookahead == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn advance(&mut self) {
        self.token_pos = self.lexer.current_pos();
        self.lookahead = self.lexer.next_token();
    }

    fn error(&self, msg: &str) -> ParseError {
        ParseError {
            message: msg.into(),
            position: Some(self.token_pos),
        }
    }

    // expr → term (('+' | '-') term)*
    fn parse_expr(&mut self) -> Result<f64, ParseError> {
        let mut left = self.parse_term()?;

        loop {
            if self.eat(Token::Plus) {
                left += self.parse_term()?;
            } else if self.eat(Token::Minus) {
                left -= self.parse_term()?;
            } else {
                break;
            }
        }

        Ok(left)
    }

    // term → unary (('*' | '/') unary)*
    fn parse_term(&mut self) -> Result<f64, ParseError> {
        let mut left = self.parse_unary()?;

        loop {
            if self.eat(Token::Star) {
                left *= self.parse_unary()?;
            } else if self.eat(Token::Slash) {
                let right = self.parse_unary()?;
                if right == 0.0 {
                    return Err(ParseError {
                        message: "division by zero".into(),
                        position: None,
                    });
                }
                left /= right;
            } else {
                break;
            }
        }

        Ok(left)
    }

    // unary → ('+' | '-') unary | primary
    fn parse_unary(&mut self) -> Result<f64, ParseError> {
        if self.eat(Token::Plus) {
            // Unary plus: pass through
            self.parse_unary()
        } else if self.eat(Token::Minus) {
            // Unary minus: negate
            Ok(-self.parse_unary()?)
        } else {
            self.parse_primary()
        }
    }

    // primary → NUMBER | '(' expr ')'
    fn parse_primary(&mut self) -> Result<f64, ParseError> {
        match self.lookahead.take() {
            Some(Token::Number(n)) if n.is_finite() => {
                self.advance();
                Ok(n)
            }
            Some(Token::Number(_)) => {
                self.advance();
                Err(self.error("invalid number"))
            }
            Some(Token::LParen) => {
                self.advance();
                let val = self.parse_expr()?;
                if !self.eat(Token::RParen) {
                    return Err(self.error("expected ')'"));
                }
                Ok(val)
            }
            Some(_) => Err(self.error("unexpected token")),
            None => Err(ParseError {
                message: "unexpected end of expression".into(),
                position: None,
            }),
        }
    }
}

/// Convenience entry point: evaluate an input string.
type ExprEvaluator = Parser;

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use agent_oxide::tools::{Tool, ToolError};

    // ── Helpers ───────────────────────────────────────────

    fn calc(expr: &str) -> String {
        Tool::execute_stream(
            &CalculatorTool,
            &format!(r#"{{"expression": "{}"}}"#, expr),
            &agent_oxide::ToolContext::default(),
        )
        .unwrap()
        .poll_done()
    }

    fn calc_err(expr: &str) -> ToolError {
        Tool::execute_stream(
            &CalculatorTool,
            &format!(r#"{{"expression": "{}"}}"#, expr),
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err()
    }

    // ── CalculatorTool integration tests ─────────────────────────────

    #[test]
    fn test_name() {
        assert_eq!(CalculatorTool.name(), "calculator");
    }

    #[test]
    fn test_description() {
        assert!(
            CalculatorTool
                .description()
                .contains("mathematical expression")
        );
    }

    #[test]
    fn test_parameters_schema() {
        let params = CalculatorTool.parameter_schema();
        assert_eq!(params["type"], "object");
        assert!(params["properties"]["expression"]["type"] == "string");
        assert!(
            params["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("expression"))
        );
        assert_eq!(params["additionalProperties"], false);
    }

    #[test]
    fn test_addition() {
        assert_eq!(calc("2 + 3"), "5");
    }
    #[test]
    fn test_subtraction() {
        assert_eq!(calc("10 - 7"), "3");
    }
    #[test]
    fn test_multiplication() {
        assert_eq!(calc("4 * 5"), "20");
    }
    #[test]
    fn test_division() {
        assert_eq!(calc("15 / 3"), "5");
    }
    #[test]
    fn test_operator_precedence() {
        assert_eq!(calc("2 + 3 * 4"), "14");
    }
    #[test]
    fn test_parentheses() {
        assert_eq!(calc("(2 + 3) * 4"), "20");
    }
    #[test]
    fn test_unary_minus() {
        assert_eq!(calc("-5 + 3"), "-2");
    }
    #[test]
    fn test_unary_plus() {
        assert_eq!(calc("+5 - 2"), "3");
    }
    #[test]
    fn test_decimal() {
        assert_eq!(calc("3.5 + 1.5"), "5");
    }
    #[test]
    fn test_nested_parentheses() {
        assert_eq!(calc("((2 + 3) * (4 - 1)) / 5"), "3");
    }

    #[test]
    fn test_float_result() {
        assert!(calc("10 / 3").starts_with("3.33"));
    }

    #[test]
    fn test_division_by_zero() {
        let err = Tool::execute_stream(
            &CalculatorTool,
            r#"{"expression": "1 / 0"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::Execution(_)));
    }

    #[test]
    fn test_invalid_json() {
        let err = Tool::execute_stream(
            &CalculatorTool,
            "garbage",
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_missing_expression_field() {
        let err = Tool::execute_stream(
            &CalculatorTool,
            r#"{"wrong": "field"}"#,
            &agent_oxide::ToolContext::default(),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[test]
    fn test_empty_expression() {
        assert!(matches!(calc_err(""), ToolError::Execution(_)));
    }
    #[test]
    fn test_unsupported_operator() {
        assert!(matches!(calc_err("2 ^ 3"), ToolError::Execution(_)));
    }
    #[test]
    fn test_trailing_operator() {
        assert!(matches!(calc_err("2 *"), ToolError::Execution(_)));
    }
    #[test]
    fn test_mismatched_parens() {
        assert!(matches!(calc_err("(2 + 3"), ToolError::Execution(_)));
    }

    // ── Parser unit tests ─────────────────────────────────────

    #[test]
    fn test_parser_simple_addition() {
        assert_eq!(Parser::evaluate("1 + 2").unwrap(), 3.0);
    }
    #[test]
    fn test_parser_whitespace_insensitive() {
        assert_eq!(Parser::evaluate("  1   +   2  ").unwrap(), 3.0);
    }
    #[test]
    fn test_parser_trailing_garbage() {
        assert!(Parser::evaluate("1 + 2 x").is_err());
    }
    #[test]
    fn test_lexer_empty_input() {
        let mut lexer = Lexer::new("");
        assert!(lexer.next_token().is_none());
    }
    #[test]
    fn test_lexer_only_whitespace() {
        let mut lexer = Lexer::new("   \t  ");
        assert!(lexer.next_token().is_none());
    }
}
