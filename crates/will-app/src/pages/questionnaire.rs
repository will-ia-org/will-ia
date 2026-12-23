//! Bloco de questionário do agente (`ask_user`) na conversa da thread.
//!
//! Cada pergunta e cada opção mostra a sua dica (contexto para decidir); toda
//! pergunta ganha "Outro" (texto livre). Responder envia o resumo à thread como
//! mensagem do usuário (o servidor faz isso em `POST /api/questionnaires/{id}/answer`).

use crate::i18n::{tr, trf};
use crate::ui::{self, Tone};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

/// Marcações de uma pergunta ainda não respondida.
#[derive(Default, Clone)]
pub struct Pick {
    pub selected: Vec<bool>,
    pub other_on: bool,
    pub other: String,
}

/// Rascunho das respostas de um questionário (uma `Pick` por pergunta).
#[derive(Default, Clone)]
pub struct QuestDraft {
    pub picks: Vec<Pick>,
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// O questionário nasceu antes de o turno `turn` começar? (ordem na conversa:
/// o bloco entra depois do turno em que o agente o criou)
pub fn before_turn(q: &Value, turn: &Value) -> bool {
    let at = |v: &Value, k: &str| DateTime::parse_from_rfc3339(&ui::s(v, k)).ok();
    match (at(q, "created_at"), at(turn, "started_at")) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

fn pick_done(p: &Pick) -> bool {
    p.selected.iter().any(|s| *s) || (p.other_on && !p.other.trim().is_empty())
}

fn answers_json(draft: &QuestDraft) -> Value {
    Value::Array(
        draft
            .picks
            .iter()
            .map(|p| {
                let selected: Vec<usize> = p
                    .selected
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| **s)
                    .map(|(i, _)| i)
                    .collect();
                let other =
                    (p.other_on && !p.other.trim().is_empty()).then(|| p.other.trim().to_string());
                json!({ "selected": selected, "other": other })
            })
            .collect(),
    )
}

fn hint(ui: &mut egui::Ui, pal: &ui::Palette, text: &str, size: f32) {
    if !text.trim().is_empty() {
        ui.label(egui::RichText::new(text).size(size).color(pal.text_weak));
    }
}

/// Desenha o bloco. Devolve `Some(respostas)` quando o usuário clica em Responder.
pub fn quest_card(
    ui: &mut egui::Ui,
    pal: &ui::Palette,
    q: &Value,
    draft: &mut QuestDraft,
    busy: bool,
) -> Option<Value> {
    let spec = q.get("spec").cloned().unwrap_or(Value::Null);
    let questions = arr(&spec, "questions");
    let answered = q.get("answered_at").is_some_and(|a| !a.is_null());
    let title = ui::s(&spec, "title");
    let dark = ui.visuals().dark_mode;
    let border = if answered {
        Tone::Success.color(dark).linear_multiply(0.6)
    } else {
        pal.accent
    };
    if draft.picks.len() != questions.len() {
        draft.picks = questions
            .iter()
            .map(|qq| Pick {
                selected: vec![false; arr(qq, "options").len()],
                ..Default::default()
            })
            .collect();
    }
    let mut submit = None;
    egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, border))
        .corner_radius(egui::CornerRadius {
            nw: 3,
            ne: 12,
            sw: 12,
            se: 12,
        })
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width() * 0.88);
            let head = if answered {
                tr("Questionário respondido")
            } else {
                tr("Claude precisa de você")
            };
            ui.label(
                egui::RichText::new(if title.is_empty() {
                    head.to_string()
                } else {
                    format!("{head} · {title}")
                })
                .font(ui::medium(13.0))
                .color(if answered {
                    Tone::Success.color(dark)
                } else {
                    pal.accent
                }),
            );
            let answers = arr(q, "answers");
            let mut section = String::new();
            for (i, qq) in questions.iter().enumerate() {
                let sec = ui::s(qq, "section");
                if !sec.is_empty() && sec != section {
                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new(&sec)
                            .font(ui::medium(14.0))
                            .color(pal.accent),
                    );
                    ui.separator();
                    section = sec;
                }
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(format!("{}. {}", i + 1, ui::s(qq, "text")))
                        .font(ui::medium(13.0))
                        .color(pal.text),
                );
                hint(ui, pal, &ui::s(qq, "hint"), 12.0);
                let opts = arr(qq, "options");
                let multiple = ui::s(qq, "kind") == "multiple";
                if answered {
                    let a = answers.get(i).cloned().unwrap_or(Value::Null);
                    let sel: Vec<usize> = arr(&a, "selected")
                        .iter()
                        .filter_map(|x| x.as_u64().map(|n| n as usize))
                        .collect();
                    ui.indent(("qa", i), |ui| {
                        for k in sel {
                            if let Some(o) = opts.get(k) {
                                ui.label(format!("✓ {}", ui::s(o, "label")));
                            }
                        }
                        let other = ui::s(&a, "other");
                        if !other.is_empty() {
                            ui.label(format!("✓ {}: {other}", tr("Outro")));
                        }
                    });
                    continue;
                }
                let Some(pick) = draft.picks.get_mut(i) else {
                    continue;
                };
                ui.add_space(2.0);
                for (k, o) in opts.iter().enumerate() {
                    let label = ui::s(o, "label");
                    let on = pick.selected.get(k).copied().unwrap_or(false);
                    let clicked = if multiple {
                        let mut v = on;
                        let r = ui.checkbox(&mut v, label).clicked();
                        if r {
                            pick.selected[k] = v;
                        }
                        r
                    } else {
                        let r = ui.radio(on, label).clicked();
                        if r {
                            pick.selected.iter_mut().for_each(|s| *s = false);
                            pick.selected[k] = true;
                            pick.other_on = false;
                        }
                        r
                    };
                    let _ = clicked;
                    ui.indent(("qh", i, k), |ui| hint(ui, pal, &ui::s(o, "hint"), 11.0));
                }
                // "Outro": sempre presente, texto livre
                let other_label = tr("Outro (escrever)");
                if multiple {
                    ui.checkbox(&mut pick.other_on, other_label);
                } else if ui.radio(pick.other_on, other_label).clicked() {
                    pick.selected.iter_mut().for_each(|s| *s = false);
                    pick.other_on = true;
                }
                if pick.other_on {
                    ui.indent(("qo", i), |ui| {
                        ui::text_area(ui, &mut pick.other, 2);
                    });
                }
            }
            if !answered {
                ui.add_space(10.0);
                let done = draft.picks.iter().all(pick_done);
                let left = draft.picks.iter().filter(|p| !pick_done(p)).count();
                ui.horizontal(|ui| {
                    let b = ui.add_enabled_ui(done && !busy, |ui| {
                        ui::primary_button(ui, tr("Responder"))
                    });
                    if b.inner.clicked() {
                        submit = Some(answers_json(draft));
                    }
                    if !done {
                        ui.label(
                            egui::RichText::new(trf("Faltam {} pergunta(s)", &[&left]))
                                .size(11.0)
                                .color(pal.text_weak),
                        );
                    } else if busy {
                        ui.label(
                            egui::RichText::new(tr("Enviando…"))
                                .size(11.0)
                                .color(pal.text_weak),
                        );
                    }
                });
            }
        });
    submit
}

/// Instante de criação (para ordenar/testar).
#[allow(dead_code)]
pub fn created_at(q: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&ui::s(q, "created_at"))
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_json_lists_marked_options_and_other() {
        let d = QuestDraft {
            picks: vec![
                Pick {
                    selected: vec![false, true, true],
                    other_on: true,
                    other: "  extra ".into(),
                },
                Pick {
                    selected: vec![false],
                    other_on: true,
                    other: "".into(),
                },
            ],
        };
        let v = answers_json(&d);
        assert_eq!(v[0]["selected"], json!([1, 2]));
        assert_eq!(v[0]["other"], json!("extra"));
        assert_eq!(v[1]["other"], Value::Null);
        assert!(pick_done(&d.picks[0]));
        assert!(!pick_done(&d.picks[1]));
    }

    #[test]
    fn block_sits_after_the_turn_that_created_it() {
        let turn = |at: &str| json!({ "started_at": at });
        let q = json!({ "created_at": "2026-12-08T10:05:00Z" });
        // criado durante o turno das 10:00: vem antes do turno das 10:30
        assert!(!before_turn(&q, &turn("2026-12-08T10:00:00Z")));
        assert!(before_turn(&q, &turn("2026-12-08T10:30:00Z")));
    }
}
