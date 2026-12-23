//! Busca inteligente (painel de threads e ferramentas da voz), no estilo da busca de arquivos do VS Code: cada termo (separado
//! por espaço) precisa casar no título OU no resumo; o termo casa como trecho contíguo ou,
//! na falta, como letras em ordem ("tlg" acha "Telegram"). Ignora maiúsculas e acentos.

use std::collections::HashSet;

/// Letra minúscula sem acento; 1 char → 1 char, para os índices continuarem valendo no texto original.
fn fold(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        _ => c,
    }
}

pub fn folded(s: &str) -> Vec<char> {
    s.chars().map(fold).collect()
}

/// Casa um termo num texto: pontuação (maior = melhor) e índices dos chars casados.
fn match_term(hay: &[char], term: &[char]) -> Option<(i32, Vec<usize>)> {
    let n = term.len();
    if n == 0 || hay.len() < n {
        return None;
    }
    // 1) trecho contíguo (preferindo início de palavra e o mais à esquerda)
    let mut best: Option<(i32, usize)> = None;
    for s in 0..=hay.len() - n {
        if hay[s..s + n] == *term {
            let word_start = s == 0 || !hay[s - 1].is_alphanumeric();
            let score = 100 + if word_start { 40 } else { 0 } - (s.min(60) as i32) / 4;
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, s));
            }
        }
    }
    if let Some((score, s)) = best {
        return Some((score, (s..s + n).collect()));
    }
    // 2) letras em ordem, sem espalhar demais (evita casar qualquer coisa em resumos longos)
    if n < 3 {
        return None;
    }
    let mut idx = Vec::with_capacity(n);
    let mut from = 0;
    for &c in term {
        let p = hay[from..].iter().position(|&h| h == c)? + from;
        idx.push(p);
        from = p + 1;
    }
    let span = idx[n - 1] - idx[0] + 1;
    if span > n * 2 + 2 {
        return None;
    }
    Some((50 - (span - n) as i32 * 3, idx))
}

#[derive(Default, Debug, PartialEq)]
pub struct Hit {
    pub score: i32,
    pub title: HashSet<usize>,
    pub summary: HashSet<usize>,
}

/// `None` se algum termo não casa nem no título nem no resumo. Query vazia casa tudo.
pub fn search(query: &str, title: &str, summary: &str) -> Option<Hit> {
    let (t, s) = (folded(title), folded(summary));
    let mut hit = Hit::default();
    for term in query.split_whitespace() {
        let term = folded(term);
        let in_title = match_term(&t, &term).map(|(sc, ix)| (sc + 30, ix, true));
        let in_summary = match_term(&s, &term).map(|(sc, ix)| (sc, ix, false));
        let (sc, ix, is_title) = match (in_title, in_summary) {
            (Some(a), Some(b)) => {
                if a.0 >= b.0 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        hit.score += sc;
        if is_title {
            hit.title.extend(ix);
        } else {
            hit.summary.extend(ix);
        }
    }
    Some(hit)
}

/// Busca "qualquer termo" (OU) num texto só: cada palavra da query que casar soma pontos;
/// termos que casam **perto uns dos outros** ganham bônus. `None` se nenhum casou.
/// Devolve a pontuação e os índices (em chars) casados, para destaque/trecho.
pub fn search_any(query: &str, text: &str) -> Option<(i32, HashSet<usize>)> {
    let hay = folded(text);
    let mut score = 0;
    let mut hits = HashSet::new();
    let mut starts = Vec::new();
    for term in query.split_whitespace() {
        if let Some((sc, ix)) = match_term(&hay, &folded(term)) {
            score += sc;
            starts.push(ix[0]);
            hits.extend(ix);
        }
    }
    if starts.is_empty() {
        return None;
    }
    if starts.len() > 1 {
        let span = starts.iter().max().unwrap() - starts.iter().min().unwrap();
        let closeness = 1.0 - (span.min(300) as f32) / 300.0;
        score += (40.0 * (starts.len() - 1) as f32 * closeness) as i32;
    }
    Some((score, hits))
}

/// "há quanto tempo" em português, para a voz falar de datas de forma natural.
pub fn time_ago(at: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (now - at).num_seconds();
    let plural = |n: i64, one: &str, many: &str| {
        if n == 1 {
            format!("há 1 {one}")
        } else {
            format!("há {n} {many}")
        }
    };
    match secs {
        s if s < 0 => "agora".into(),
        s if s < 60 => "agora há pouco".into(),
        s if s < 3_600 => plural(s / 60, "minuto", "minutos"),
        s if s < 86_400 => plural(s / 3_600, "hora", "horas"),
        s if s < 7 * 86_400 => plural(s / 86_400, "dia", "dias"),
        s if s < 30 * 86_400 => plural(s / (7 * 86_400), "semana", "semanas"),
        s if s < 365 * 86_400 => plural(s / (30 * 86_400), "mês", "meses"),
        s => plural(s / (365 * 86_400), "ano", "anos"),
    }
}

/// Faixas contíguas (índices de char, fim exclusivo) onde cada termo da query aparece **inteiro**
/// no texto (todas as ocorrências), ignorando acentos/maiúsculas. Serve para destacar no texto.
pub fn term_ranges(query: &str, text: &str) -> Vec<(usize, usize)> {
    let hay = folded(text);
    let mut out: Vec<(usize, usize)> = Vec::new();
    for term in query.split_whitespace() {
        let t = folded(term);
        if t.is_empty() || hay.len() < t.len() {
            continue;
        }
        let mut i = 0;
        while i + t.len() <= hay.len() {
            if hay[i..i + t.len()] == t[..] {
                out.push((i, i + t.len()));
                i += t.len();
            } else {
                i += 1;
            }
        }
    }
    out.sort();
    // junta faixas que se sobrepõem ou encostam
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in out {
        match merged.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

/// Trecho do `text` (≈ `radius` chars de cada lado) em volta do primeiro casamento.
pub fn snippet(text: &str, hits: &HashSet<usize>, radius: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let first = hits.iter().min().copied().unwrap_or(0);
    let start = first.saturating_sub(radius);
    let end = (first + radius).min(chars.len());
    let body: String = chars[start..end]
        .iter()
        .collect::<String>()
        .replace('\n', " ");
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        body.trim(),
        if end < chars.len() { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_everything() {
        assert!(search("  ", "a", "b").is_some());
    }

    #[test]
    fn substring_in_title_or_summary_ignoring_case_and_accents() {
        assert!(search("conexao", "Conexão com o Telegram", "").is_some());
        assert!(search("TELEG", "x", "falamos do telegram ontem").is_some());
        assert!(search("zzz", "x", "y").is_none());
    }

    #[test]
    fn terms_may_split_between_title_and_summary() {
        // "tele" só no título, "deploy" só no resumo
        let h = search("tele deploy", "Telegram bot", "ajuste do deploy").unwrap();
        assert!(!h.title.is_empty() && !h.summary.is_empty());
        assert!(search("tele zzz", "Telegram", "deploy").is_none());
    }

    #[test]
    fn fuzzy_letters_in_order_but_not_scattered() {
        assert!(search("tlg", "Telegram", "").is_some());
        assert!(search("abc", "a-----------b-----------c", "").is_none());
    }

    #[test]
    fn any_mode_ranks_close_terms_higher_and_ignores_misses() {
        let near = search_any("deploy erro", "o deploy deu erro ontem")
            .unwrap()
            .0;
        let far = search_any("deploy erro", &format!("deploy {} erro", "x ".repeat(200)))
            .unwrap()
            .0;
        let one = search_any("deploy erro", "só deploy aqui").unwrap().0;
        assert!(near > far && far >= one);
        assert!(search_any("zzz", "deploy").is_none());
        let (_, h) = search_any("ontem", "o deploy deu erro ontem").unwrap();
        assert!(snippet("o deploy deu erro ontem", &h, 5).contains("ontem"));
    }

    #[test]
    fn term_ranges_find_whole_terms_and_merge() {
        let r = term_ranges("deploy erro", "Deu ERRO no deploy; deploy de novo");
        assert_eq!(r, vec![(4, 8), (12, 18), (20, 26)]);
        assert!(term_ranges("zzz", "abc").is_empty());
    }

    #[test]
    fn time_ago_is_human() {
        let now = chrono::Utc::now();
        let ago = |s: i64| time_ago(now - chrono::Duration::seconds(s), now);
        assert_eq!(ago(10), "agora há pouco");
        assert_eq!(ago(60), "há 1 minuto");
        assert_eq!(ago(3 * 3600), "há 3 horas");
        assert_eq!(ago(86_400), "há 1 dia");
        assert_eq!(ago(15 * 86_400), "há 2 semanas");
        assert_eq!(ago(70 * 86_400), "há 2 meses");
        assert_eq!(ago(800 * 86_400), "há 2 anos");
    }

    #[test]
    fn title_beats_summary_and_prefix_beats_middle() {
        let a = search("bug", "Bug do scroll", "").unwrap().score;
        let b = search("bug", "x", "um bug aqui").unwrap().score;
        let c = search("bug", "debug geral", "").unwrap().score;
        assert!(a > b && a > c);
    }
}
