//! Split using the same delimiters as the Cypher lexer. Keep quoted text
//! verbatim. A comment acts as whitespace, never as a statement boundary.
use super::Result;

#[derive(Default)]
enum State {
    #[default]
    Normal,
    Block,
    Quoted(char),
}

#[derive(Default)]
pub(super) struct Buffer {
    state: State,
    text: String,
}

impl Buffer {
    pub(super) fn is_empty(&self) -> bool {
        self.text.is_empty() && matches!(self.state, State::Normal)
    }

    fn emit(&mut self, run: &mut impl FnMut(&str) -> Result<()>) -> Result<()> {
        let query = self.text.trim();
        if query.starts_with(':') {
            return Err("commands must occupy a line of their own".into());
        }
        if !query.is_empty() {
            run(query)?;
        }
        self.text.clear();
        Ok(())
    }

    pub(super) fn push(
        &mut self,
        line: &str,
        mut run: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let mut input = line.chars().peekable();
        while let Some(ch) = input.next() {
            match self.state {
                State::Normal => match ch {
                    ';' => self.emit(&mut run)?,
                    '/' if input.next_if_eq(&'/').is_some() => {
                        for c in input.by_ref() {
                            if matches!(c, '\r' | '\n') {
                                if !self.text.is_empty() {
                                    self.text.push(c);
                                }
                                break;
                            }
                        }
                    }
                    '/' if input.next_if_eq(&'*').is_some() => {
                        self.state = State::Block;
                        if !self.text.is_empty() {
                            self.text.push(' ');
                        }
                    }
                    '\'' | '"' | '`' => {
                        self.state = State::Quoted(ch);
                        self.text.push(ch);
                    }
                    _ if self.text.is_empty() && ch.is_whitespace() => {}
                    _ => self.text.push(ch),
                },
                State::Block => {
                    if ch == '*' && input.next_if_eq(&'/').is_some() {
                        self.state = State::Normal;
                    }
                }
                State::Quoted(quote) => {
                    self.text.push(ch);
                    if ch == quote {
                        if input.next_if_eq(&quote).is_some() {
                            self.text.push(quote);
                        } else {
                            self.state = State::Normal;
                        }
                    } else if ch == '\\'
                        && quote != '`'
                        && let Some(escaped) = input.next()
                    {
                        self.text.push(escaped);
                    }
                }
            }
            if self.text.len() > 1_048_576 {
                return Err("statement exceeds 1 MiB".into());
            }
        }
        Ok(())
    }

    pub(super) fn finish(self, mut run: impl FnMut(&str) -> Result<()>) -> Result<()> {
        let mut buffer = self;
        match buffer.state {
            State::Normal => buffer.emit(&mut run),
            State::Block => Err("unterminated block comment".into()),
            State::Quoted(_) => Err("unterminated quote".into()),
        }
    }
}
