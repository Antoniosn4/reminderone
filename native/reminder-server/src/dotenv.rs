//! Leitura de `.env` com a gramática do python-dotenv 1.0.1 (o que o servidor
//! Python usava), para o mesmo arquivo dar as mesmas variáveis:
//!
//! - linha que não se entende é pulada, e a leitura segue;
//! - `export ` opcional, chave entre aspas simples ou sem aspas (`[^=#\s]+`);
//! - valor entre `'…'` (escapes `\\` e `\'`), entre `"…"` (escapes `\\ \' \" \a
//!   \b \f \n \r \t \v`, pode ter várias linhas) ou sem aspas (até o fim da
//!   linha, cortando ` #comentário` e espaços no fim);
//! - `${NOME}` e `${NOME:-padrão}` são expandidos (o ambiente vence o arquivo);
//! - o BOM do UTF-8 **não** é removido: como no Python, ele vira parte do nome
//!   da primeira variável, que assim não é lida.

use std::collections::HashMap;

struct Reader {
    chars: Vec<char>,
    pos: usize,
}

struct Failed;

fn hws(c: char) -> bool {
    c.is_whitespace() && c != '\r' && c != '\n'
}

impl Reader {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn at_end(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn skip_while(&mut self, keep: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&keep) {
            self.pos += 1;
        }
    }

    fn starts_with(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(offset, c)| self.chars.get(self.pos + offset) == Some(&c))
    }

    /// `[^\S\r\n]*(?:\r\n|\n|\r|$)`
    fn end_of_line(&mut self) -> Result<(), Failed> {
        let start = self.pos;
        self.skip_while(hws);
        if self.at_end() {
            return Ok(());
        }
        if self.starts_with("\r\n") {
            self.pos += 2;
            return Ok(());
        }
        if matches!(self.peek(), Some('\n' | '\r')) {
            self.pos += 1;
            return Ok(());
        }
        self.pos = start;
        Err(Failed)
    }

    /// `[^\r\n]*(?:\r|\n|\r\n)?` — o resto da linha depois de um erro.
    fn rest_of_line(&mut self) {
        self.skip_while(|c| c != '\r' && c != '\n');
        // A alternativa `\r` vem antes de `\r\n`: num CRLF só o `\r` é consumido
        // aqui, e o `\n` cai no espaço em branco do próximo par.
        if matches!(self.peek(), Some('\r' | '\n')) {
            self.pos += 1;
        }
    }

    /// `'([^']+)'` — chave entre aspas simples, sem escapes.
    fn single_quoted_key(&mut self) -> Result<String, Failed> {
        let start = self.pos;
        self.pos += 1;
        let first = self.pos;
        self.skip_while(|c| c != '\'');
        if self.pos == first || self.at_end() {
            self.pos = start;
            return Err(Failed);
        }
        let key = self.chars[first..self.pos].iter().collect();
        self.pos += 1;
        Ok(key)
    }

    /// Valor entre aspas `quote`, aceitando `\<quote>` dentro.
    fn quoted(&mut self, quote: char) -> Result<String, Failed> {
        let start = self.pos;
        self.pos += 1;
        let mut raw = String::new();
        loop {
            match self.peek() {
                None => {
                    self.pos = start;
                    return Err(Failed);
                }
                Some('\\') if self.chars.get(self.pos + 1) == Some(&quote) => {
                    raw.push('\\');
                    raw.push(quote);
                    self.pos += 2;
                }
                Some(c) if c == quote => {
                    self.pos += 1;
                    return Ok(raw);
                }
                Some(c) => {
                    raw.push(c);
                    self.pos += 1;
                }
            }
        }
    }
}

fn decode_escapes(raw: &str, double: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let decoded = match chars.peek().copied() {
            Some('\\') => Some('\\'),
            Some('\'') => Some('\''),
            Some('"') if double => Some('"'),
            Some('a') if double => Some('\u{7}'),
            Some('b') if double => Some('\u{8}'),
            Some('f') if double => Some('\u{c}'),
            Some('n') if double => Some('\n'),
            Some('r') if double => Some('\r'),
            Some('t') if double => Some('\t'),
            Some('v') if double => Some('\u{b}'),
            _ => None,
        };
        match decoded {
            Some(value) => {
                out.push(value);
                chars.next();
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `re.sub(r"\s+#.*", "", part).rstrip()`
fn unquoted(part: &[char]) -> String {
    let mut end = part.len();
    let mut index = 0;
    while index < part.len() {
        if part[index].is_whitespace() {
            let mut run = index;
            while run < part.len() && part[run].is_whitespace() {
                run += 1;
            }
            if part.get(run) == Some(&'#') {
                end = index;
                break;
            }
            index = run;
        } else {
            index += 1;
        }
    }
    part[..end].iter().collect::<String>().trim_end().to_string()
}

/// Uma linha lida: chave (`None` = comentário) e valor (`None` = sem `=`).
type Binding = (Option<String>, Option<String>);

fn parse_binding(reader: &mut Reader) -> Result<Option<Binding>, Failed> {
    reader.skip_while(char::is_whitespace);
    if reader.at_end() {
        return Ok(None);
    }
    // (?:export[^\S\r\n]+)?
    if reader.starts_with("export") && reader.chars.get(reader.pos + 6).is_some_and(|&c| hws(c)) {
        reader.pos += 6;
        reader.skip_while(hws);
    }
    let key = match reader.peek() {
        Some('#') => None,
        Some('\'') => Some(reader.single_quoted_key()?),
        _ => {
            let start = reader.pos;
            reader.skip_while(|c| c != '=' && c != '#' && !c.is_whitespace());
            if reader.pos == start {
                return Err(Failed);
            }
            Some(reader.chars[start..reader.pos].iter().collect())
        }
    };
    reader.skip_while(hws);
    let value = if reader.peek() == Some('=') {
        reader.pos += 1;
        reader.skip_while(hws);
        Some(match reader.peek() {
            Some('\'') => decode_escapes(&reader.quoted('\'')?, false),
            Some('"') => decode_escapes(&reader.quoted('"')?, true),
            None | Some('\n' | '\r') => String::new(),
            Some(_) => {
                let start = reader.pos;
                reader.skip_while(|c| c != '\r' && c != '\n');
                unquoted(&reader.chars[start..reader.pos])
            }
        })
    } else {
        None
    };
    // (?:[^\S\r\n]*#[^\r\n]*)?
    let before_comment = reader.pos;
    reader.skip_while(hws);
    if reader.peek() == Some('#') {
        reader.skip_while(|c| c != '\r' && c != '\n');
    } else {
        reader.pos = before_comment;
    }
    reader.end_of_line()?;
    Ok(Some((key, value)))
}

/// Os pares do arquivo, na ordem (valor `None` = linha `CHAVE` sem `=`).
pub fn parse(text: &str) -> Vec<(String, Option<String>)> {
    let mut reader = Reader { chars: text.chars().collect(), pos: 0 };
    let mut bindings = Vec::new();
    loop {
        match parse_binding(&mut reader) {
            Ok(None) => break,
            Ok(Some((Some(key), value))) => bindings.push((key, value)),
            Ok(Some((None, _))) => {}
            Err(Failed) => reader.rest_of_line(),
        }
        if reader.at_end() {
            break;
        }
    }
    bindings
}

/// `${NOME}` / `${NOME:-padrão}`, olhando primeiro o ambiente e depois o arquivo.
fn interpolate(value: &str, from_file: &HashMap<String, Option<String>>, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(close) = after.find('}') else { break };
        let inner = &after[..close];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        if name.contains(':') {
            out.push_str(&rest[..start + 2]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..start]);
        let resolved = env(name).or_else(|| from_file.get(name).cloned().flatten()).or(default.map(String::from));
        out.push_str(&resolved.unwrap_or_default());
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// `load_dotenv(path, override=False)`: só define o que o ambiente ainda não tem.
pub fn load(text: &str) {
    let env_get = |name: &str| std::env::var(name).ok();
    let mut resolved: HashMap<String, Option<String>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for (name, value) in parse(text) {
        let value = value.map(|value| interpolate(&value, &resolved, &env_get));
        if !resolved.contains_key(&name) {
            order.push(name.clone());
        }
        resolved.insert(name, value);
    }
    for name in order {
        if name.is_empty() || name.contains('=') || name.contains('\0') || std::env::var_os(&name).is_some() {
            continue;
        }
        if let Some(Some(value)) = resolved.get(&name) {
            if !value.contains('\0') {
                std::env::set_var(&name, value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(text: &str) -> Vec<(String, Option<String>)> {
        parse(text)
    }

    fn one(key: &str, value: &str) -> (String, Option<String>) {
        (key.to_string(), Some(value.to_string()))
    }

    #[test]
    fn aspas_comentarios_e_export() {
        assert_eq!(
            pairs("A=\"entre aspas\"  # c\nB=x,y # c\nexport C='simples'\n# só comentário\nD=a=b=c\n E = d  \n"),
            vec![one("A", "entre aspas"), one("B", "x,y"), one("C", "simples"), one("D", "a=b=c"), one("E", "d")]
        );
    }

    #[test]
    fn linha_invalida_e_pulada() {
        assert_eq!(pairs("A=1\nlinha invalida sem igual\nB=2\n'sem fim\nC=3"), vec![one("A", "1"), one("B", "2"), one("C", "3")]);
        assert_eq!(pairs("'CHAVE X'=1\n''=2\nD=4"), vec![one("CHAVE X", "1"), one("D", "4")]);
    }

    #[test]
    fn bom_fica_no_nome_e_crlf_funciona() {
        assert_eq!(pairs("\u{feff}A=1\r\nB=2\r\n"), vec![one("\u{feff}A", "1"), one("B", "2")]);
    }

    #[test]
    fn escapes_e_varias_linhas() {
        assert_eq!(pairs("A=\"l1\\nl2\\t\\\"q\\\"\"\nB='a\\'b\\n'\nC=\"x\ny\""), vec![
            one("A", "l1\nl2\t\"q\""),
            one("B", "a'b\\n"),
            one("C", "x\ny"),
        ]);
    }

    #[test]
    fn sem_valor_e_vazio() {
        assert_eq!(pairs("A\nB=\nC=#x\nD=a#b"), vec![("A".into(), None), one("B", ""), one("C", "#x"), one("D", "a#b")]);
    }

    #[test]
    fn interpolacao() {
        let file: HashMap<String, Option<String>> = [("BASE".to_string(), Some("http://x".to_string()))].into();
        let env = |name: &str| (name == "HOME_T").then(|| "C:/u".to_string());
        assert_eq!(interpolate("${BASE}/api", &file, &env), "http://x/api");
        assert_eq!(interpolate("${HOME_T}/a ${NADA:-pad} ${NADA}", &file, &env), "C:/u/a pad ");
    }
}
