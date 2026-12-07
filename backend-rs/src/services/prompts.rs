//! プロンプトテンプレート（Java: service/llm/PromptLoaderService.java + resources/prompts）。
//! `${name}` を値で置換する（commons-text の StringSubstitutor 相当。null は空文字）。
//! テンプレートはバイナリに埋め込み、`KAKEIBO_PROMPTS_DIR` があればそちらを優先する。

use std::path::PathBuf;

const EMBEDDED: &[(&str, &str)] = &[
    ("prompts/chat/system.md", include_str!("../../prompts/chat/system.md")),
    ("prompts/receipt/correct.md", include_str!("../../prompts/receipt/correct.md")),
    ("prompts/receipt/direct.md", include_str!("../../prompts/receipt/direct.md")),
    ("prompts/receipt/extract.md", include_str!("../../prompts/receipt/extract.md")),
];

pub struct Prompts {
    dir: Option<PathBuf>,
}

impl Prompts {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Prompts { dir }
    }

    fn template(&self, path: &str) -> Result<String, String> {
        if let Some(dir) = &self.dir {
            let rel = path.strip_prefix("prompts/").unwrap_or(path);
            if let Ok(s) = std::fs::read_to_string(dir.join(rel)) {
                return Ok(s);
            }
        }
        EMBEDDED
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, s)| s.to_string())
            .ok_or_else(|| format!("プロンプトテンプレートの読み込みに失敗しました: {path}"))
    }

    pub fn load(&self, path: &str, vars: &[(&str, Option<&str>)]) -> Result<String, String> {
        Ok(fill(&self.template(path)?, vars))
    }
}

/// `${key}` を置換する。未知のキーはそのまま残す。`$${` はエスケープ（`${` を出力）。
pub fn fill(template: &str, vars: &[(&str, Option<&str>)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find("${") {
        // エスケープ: 直前が '$'
        if pos > 0 && rest.as_bytes()[pos - 1] == b'$' {
            out.push_str(&rest[..pos - 1]);
            out.push_str("${");
            rest = &rest[pos + 2..];
            continue;
        }
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        match after.find('}') {
            Some(end) => {
                let key = &after[..end];
                match vars.iter().find(|(k, _)| *k == key) {
                    Some((_, v)) => out.push_str(v.unwrap_or("")),
                    None => {
                        out.push_str("${");
                        out.push_str(key);
                        out.push('}');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[pos..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_variables() {
        assert_eq!(fill("a ${x} b ${y} ${z}", &[("x", Some("1")), ("y", None)]), "a 1 b  ${z}");
        assert_eq!(fill("$${x}", &[("x", Some("1"))]), "${x}");
    }

    #[test]
    fn embedded_templates_exist() {
        let p = Prompts::new(None);
        let s = p.load("prompts/chat/system.md", &[("financialContext", Some("CTX"))]).unwrap();
        assert!(s.ends_with("CTX") || s.contains("CTX"));
        assert!(!s.contains("${financialContext}"));
    }
}
