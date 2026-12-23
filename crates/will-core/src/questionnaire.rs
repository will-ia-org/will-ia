//! Questionário do agente (`ask_user`): perguntas com opções que aparecem como
//! um bloco na conversa da thread; a resposta volta como mensagem do usuário.
//!
//! Regras: toda pergunta e toda opção têm **dica** obrigatória (contexto para o
//! usuário decidir) e toda pergunta ganha "Outro" (texto livre) na tela.

use crate::ThreadId;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_QUESTIONS: usize = 8;
pub const MAX_OPTIONS: usize = 8;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_TEXT_CHARS: usize = 300;
pub const MAX_HINT_CHARS: usize = 600;
pub const MAX_LABEL_CHARS: usize = 120;
pub const MAX_SECTION_CHARS: usize = 120;
pub const MAX_OTHER_CHARS: usize = 2000;
/// Dica mínima: uma palavra solta não explica nada.
pub const MIN_HINT_CHARS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// Uma opção só (ou "Outro").
    Single,
    /// Várias opções (e/ou "Outro").
    Multiple,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QOption {
    pub label: String,
    /// O que a opção significa/como seria na prática (obrigatória).
    pub hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Título do grupo (opcional): perguntas seguidas com a mesma seção ficam
    /// agrupadas sob ele na tela e na mensagem de resposta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    pub text: String,
    /// Explica a pergunta com mais detalhe (obrigatória).
    pub hint: String,
    pub kind: QuestionKind,
    pub options: Vec<QOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionnaireSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub questions: Vec<Question>,
}

/// Resposta a uma pergunta: índices das opções marcadas e/ou texto de "Outro".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub selected: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
}

/// Questionário gravado (com a resposta, quando já respondido).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Questionnaire {
    pub id: String,
    pub thread_id: ThreadId,
    pub created_at: DateTime<Utc>,
    pub spec: QuestionnaireSpec,
    #[serde(default)]
    pub answered_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub answers: Option<Vec<Answer>>,
    #[serde(default)]
    pub answered_by: Option<String>,
}

fn text_of(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn check(what: &str, s: &str, min: usize, max: usize) -> Result<(), String> {
    let n = s.chars().count();
    if n == 0 {
        return Err(format!("{what}: obrigatório"));
    }
    if n < min {
        return Err(format!(
            "{what}: curto demais ({n} caracteres; mínimo {min}) — explique melhor"
        ));
    }
    if n > max {
        return Err(format!(
            "{what}: longo demais ({n} caracteres; máximo {max})"
        ));
    }
    Ok(())
}

/// Valida e normaliza os argumentos da ferramenta `ask_user`.
pub fn parse_spec(args: &Value) -> Result<QuestionnaireSpec, String> {
    let title = text_of(args, "title");
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(format!("title: longo demais (máximo {MAX_TITLE_CHARS})"));
    }
    let qs = args
        .get("questions")
        .and_then(|q| q.as_array())
        .ok_or("questions: lista obrigatória")?;
    if qs.is_empty() {
        return Err("questions: precisa de ao menos 1 pergunta".into());
    }
    if qs.len() > MAX_QUESTIONS {
        return Err(format!("questions: no máximo {MAX_QUESTIONS} perguntas"));
    }
    let mut questions = Vec::new();
    for (i, q) in qs.iter().enumerate() {
        let n = i + 1;
        let section = text_of(q, "section");
        if section.chars().count() > MAX_SECTION_CHARS {
            return Err(format!(
                "pergunta {n} (section): longa demais (máximo {MAX_SECTION_CHARS})"
            ));
        }
        let text = text_of(q, "text");
        check(&format!("pergunta {n} (text)"), &text, 1, MAX_TEXT_CHARS)?;
        let hint = text_of(q, "hint");
        check(
            &format!("pergunta {n} (hint)"),
            &hint,
            MIN_HINT_CHARS,
            MAX_HINT_CHARS,
        )?;
        let kind = match text_of(q, "kind").as_str() {
            "single" => QuestionKind::Single,
            "multiple" => QuestionKind::Multiple,
            other => {
                return Err(format!(
                    "pergunta {n} (kind): use \"single\" ou \"multiple\" (veio {other:?})"
                ))
            }
        };
        let opts = q
            .get("options")
            .and_then(|o| o.as_array())
            .ok_or_else(|| format!("pergunta {n} (options): lista obrigatória"))?;
        if opts.is_empty() {
            return Err(format!(
                "pergunta {n} (options): precisa de ao menos 1 opção"
            ));
        }
        if opts.len() > MAX_OPTIONS {
            return Err(format!(
                "pergunta {n} (options): no máximo {MAX_OPTIONS} opções (\"Outro\" é automático)"
            ));
        }
        let mut options: Vec<QOption> = Vec::new();
        for (j, o) in opts.iter().enumerate() {
            let m = j + 1;
            let label = text_of(o, "label");
            check(
                &format!("pergunta {n}, opção {m} (label)"),
                &label,
                1,
                MAX_LABEL_CHARS,
            )?;
            let hint = text_of(o, "hint");
            check(
                &format!("pergunta {n}, opção {m} (hint)"),
                &hint,
                MIN_HINT_CHARS,
                MAX_HINT_CHARS,
            )?;
            if options.iter().any(|x| x.label.eq_ignore_ascii_case(&label)) {
                return Err(format!("pergunta {n}: opção \"{label}\" repetida"));
            }
            options.push(QOption { label, hint });
        }
        questions.push(Question {
            section: Some(section).filter(|x| !x.is_empty()),
            text,
            hint,
            kind,
            options,
        });
    }
    Ok(QuestionnaireSpec {
        title: Some(title).filter(|t| !t.is_empty()),
        questions,
    })
}

/// Confere as respostas do usuário contra o questionário: uma por pergunta,
/// índices válidos, única escolha com no máximo uma opção e nada vazio.
pub fn check_answers(spec: &QuestionnaireSpec, answers: &[Answer]) -> Result<Vec<Answer>, String> {
    if answers.len() != spec.questions.len() {
        return Err(format!(
            "esperava {} respostas, vieram {}",
            spec.questions.len(),
            answers.len()
        ));
    }
    let mut out = Vec::new();
    for (i, (q, a)) in spec.questions.iter().zip(answers).enumerate() {
        let n = i + 1;
        let mut selected = a.selected.clone();
        selected.sort_unstable();
        selected.dedup();
        if let Some(bad) = selected.iter().find(|&&s| s >= q.options.len()) {
            return Err(format!("pergunta {n}: opção {bad} não existe"));
        }
        let other = a
            .other
            .as_deref()
            .map(str::trim)
            .filter(|o| !o.is_empty())
            .map(str::to_string);
        if let Some(o) = &other {
            if o.chars().count() > MAX_OTHER_CHARS {
                return Err(format!("pergunta {n}: texto de \"Outro\" longo demais"));
            }
        }
        if q.kind == QuestionKind::Single && selected.len() + usize::from(other.is_some()) > 1 {
            return Err(format!(
                "pergunta {n}: escolha única — marque uma opção OU escreva em \"Outro\""
            ));
        }
        if selected.is_empty() && other.is_none() {
            return Err(format!("pergunta {n}: sem resposta"));
        }
        out.push(Answer { selected, other });
    }
    Ok(out)
}

/// Texto da mensagem que o app envia como se fosse o usuário, em Markdown:
/// título, data de envio, seções (se houver), cada pergunta em negrito com as
/// opções marcadas em lista e o texto de "Outro" como "Detalhes adicionais".
/// `sent_at` já vem formatado (fuso do usuário).
pub fn answers_message(spec: &QuestionnaireSpec, answers: &[Answer], sent_at: &str) -> String {
    let mut s = format!(
        "## {}\n\n**Enviado em:** {sent_at}\n\n---\n",
        spec.title.as_deref().unwrap_or("Respostas do questionário")
    );
    let mut section: Option<&str> = None;
    for (q, a) in spec.questions.iter().zip(answers) {
        if let Some(sec) = q.section.as_deref() {
            if section != Some(sec) {
                s.push_str(&format!("\n### {sec}\n"));
                section = Some(sec);
            }
        }
        s.push_str(&format!("\n**{}**\n\n", q.text));
        for o in a.selected.iter().filter_map(|&k| q.options.get(k)) {
            s.push_str(&format!("- {}\n", o.label));
        }
        if let Some(other) = &a.other {
            s.push_str("- Outro\n");
            s.push_str(&format!("\n*Detalhes adicionais:* {other}\n"));
        }
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn good() -> Value {
        json!({
            "title": "Escolha do ambiente",
            "questions": [
                {"text": "Qual ambiente?", "hint": "Onde a mudança será aplicada primeiro.",
                 "kind": "single",
                 "options": [
                    {"label": "Produção", "hint": "Afeta os clientes reais imediatamente."},
                    {"label": "Homologação", "hint": "Cópia de testes, sem impacto em clientes."}
                 ]},
                {"text": "Quais módulos?", "hint": "Pode marcar mais de um módulo afetado.",
                 "kind": "multiple",
                 "options": [
                    {"label": "Vendas", "hint": "Pedidos, orçamentos e notas fiscais."},
                    {"label": "Estoque", "hint": "Entradas, saídas e inventário."}
                 ]}
            ]
        })
    }

    #[test]
    fn parses_a_valid_questionnaire() {
        let s = parse_spec(&good()).unwrap();
        assert_eq!(s.title.as_deref(), Some("Escolha do ambiente"));
        assert_eq!(s.questions.len(), 2);
        assert_eq!(s.questions[1].kind, QuestionKind::Multiple);
    }

    #[test]
    fn hints_are_mandatory_on_questions_and_options() {
        let mut v = good();
        v["questions"][0]["hint"] = json!("");
        assert!(parse_spec(&v).unwrap_err().contains("pergunta 1 (hint)"));
        let mut v = good();
        v["questions"][0].as_object_mut().unwrap().remove("hint");
        assert!(parse_spec(&v).unwrap_err().contains("pergunta 1 (hint)"));
        let mut v = good();
        v["questions"][1]["options"][0]["hint"] = json!("");
        assert!(parse_spec(&v)
            .unwrap_err()
            .contains("pergunta 2, opção 1 (hint)"));
        let mut v = good();
        v["questions"][1]["options"][1]["hint"] = json!("curta");
        assert!(parse_spec(&v).unwrap_err().contains("curto demais"));
    }

    #[test]
    fn rejects_bad_shapes() {
        let mut v = good();
        v["questions"][0]["kind"] = json!("varias");
        assert!(parse_spec(&v).unwrap_err().contains("kind"));
        assert!(parse_spec(&json!({"questions": []})).is_err());
        assert!(parse_spec(&json!({})).is_err());
        let mut v = good();
        v["questions"][0]["options"][1]["label"] = json!("produção");
        assert!(parse_spec(&v).unwrap_err().contains("repetida"));
    }

    #[test]
    fn answers_are_checked_and_summarized() {
        let spec = parse_spec(&good()).unwrap();
        let ans = vec![
            Answer {
                selected: vec![0],
                other: None,
            },
            Answer {
                selected: vec![0],
                other: Some(" Relatórios ".into()),
            },
        ];
        let ok = check_answers(&spec, &ans).unwrap();
        assert_eq!(ok[1].other.as_deref(), Some("Relatórios"));
        let msg = answers_message(&spec, &ok, "08/12/2026 14:03:22");
        assert!(msg
            .starts_with("## Escolha do ambiente\n\n**Enviado em:** 08/12/2026 14:03:22\n\n---\n"));
        assert!(msg.contains("**Qual ambiente?**\n\n- Produção\n"));
        assert!(msg.contains(
            "**Quais módulos?**\n\n- Vendas\n- Outro\n\n*Detalhes adicionais:* Relatórios"
        ));
        // sem seções, sem cabeçalhos ###
        assert!(!msg.contains("###"));
    }

    #[test]
    fn sections_group_consecutive_questions() {
        let mut v = good();
        v["questions"][0]["section"] = json!("Entrega");
        v["questions"][1]["section"] = json!("Entrega");
        v["questions"].as_array_mut().unwrap().push(json!({
            "section": "Detalhes", "text": "Algo mais?", "hint": "Uma observação final para fechar.",
            "kind": "single",
            "options": [{"label": "Não", "hint": "Nada além do que já foi dito acima."}]
        }));
        let spec = parse_spec(&v).unwrap();
        let ans: Vec<Answer> = (0..3)
            .map(|_| Answer {
                selected: vec![0],
                other: None,
            })
            .collect();
        let msg = answers_message(&spec, &ans, "x");
        assert_eq!(msg.matches("### Entrega").count(), 1);
        assert_eq!(msg.matches("### Detalhes").count(), 1);
        assert!(msg.find("### Entrega").unwrap() < msg.find("### Detalhes").unwrap());
        assert!(msg.trim_end().ends_with("- Não"));
    }

    #[test]
    fn answer_rules() {
        let spec = parse_spec(&good()).unwrap();
        let a = |selected: Vec<usize>, other: Option<&str>| Answer {
            selected,
            other: other.map(str::to_string),
        };
        // faltando resposta
        assert!(check_answers(&spec, &[a(vec![0], None)]).is_err());
        // pergunta sem nada
        assert!(check_answers(&spec, &[a(vec![], None), a(vec![0], None)]).is_err());
        // única com opção + outro
        assert!(check_answers(&spec, &[a(vec![0], Some("x")), a(vec![0], None)]).is_err());
        // só "Outro" vale
        assert!(check_answers(&spec, &[a(vec![], Some("Dev")), a(vec![1], None)]).is_ok());
        // índice inexistente
        assert!(check_answers(&spec, &[a(vec![5], None), a(vec![0], None)]).is_err());
    }
}
