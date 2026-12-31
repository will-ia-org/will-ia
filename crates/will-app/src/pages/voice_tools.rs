//! Voz: acompanha, em tempo real, cada chamada de ferramenta da voz (buscar threads,
//! buscar mensagens, ver o contexto de uma mensagem): argumentos, quando começou, se
//! ainda está em execução (cronômetro ao vivo), quanto demorou e o resultado.
//! Não mostra a fala/transcrição (de propósito: não gasta tokens nem tela).
//! Dados: `Event::VoiceTool` (fases `started` → `done`/`error`).

use super::Cx;
use crate::i18n::{tr, trf};
use crate::ui::{self, Tone};
use egui::RichText;
use serde_json::Value;
use std::time::Duration;
use will_core::Event;

/// Quantas chamadas manter na tela.
const MAX_CALLS: usize = 200;

struct Call {
    call_id: String,
    tool: String,
    args: Value,
    at: chrono::DateTime<chrono::Utc>,
    /// Relógio local para o cronômetro ao vivo (não depende do relógio do servidor).
    seen: web_time::Instant,
    /// `started` | `done` | `error`
    phase: String,
    duration_ms: Option<u64>,
    result: Option<Value>,
    error: Option<String>,
}

#[derive(Default)]
pub struct VoiceToolsPage {
    /// Mais recente primeiro.
    calls: Vec<Call>,
}

fn tool_label(tool: &str) -> &'static str {
    match tool {
        "search_threads" => tr("Buscar threads"),
        "search_messages" => tr("Buscar mensagens"),
        "message_context" => tr("Contexto da mensagem"),
        "send_to_thread" => tr("Enviar à thread"),
        _ => tr("Ferramenta"),
    }
}

fn fmt_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", ms as f64 / 1000.0)
    }
}

fn short(s: &str, n: usize) -> String {
    let s = s.trim().replace('\n', " ");
    if s.chars().count() <= n {
        s
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Uma linha do resultado, já pronta para desenhar.
struct Row {
    /// Etiqueta colorida (nome da thread, posição…).
    tag: String,
    title: String,
    body: String,
    /// Peso da busca (barra proporcional ao maior do resultado).
    score: Option<u64>,
    /// Mensagem-alvo do contexto.
    target: bool,
}

/// (resumo de uma linha, linhas) do resultado de cada ferramenta.
fn summarize(tool: &str, r: &Value) -> (String, Vec<Row>) {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let items = |k: &str| {
        r.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    match tool {
        "search_threads" => {
            let rows = items("threads")
                .iter()
                .map(|t| Row {
                    tag: String::new(),
                    title: short(&s(t, "title"), 70),
                    body: short(&s(t, "summary"), 140),
                    score: Some(n(t, "score")),
                    target: false,
                })
                .collect();
            (trf("{} thread(s) encontrada(s)", &[&n(r, "found")]), rows)
        }
        "search_messages" if s(r, "scope") == "last_messages" => {
            let rows = items("messages")
                .iter()
                .map(|m| Row {
                    tag: format!("#{} · {}", n(m, "n"), s(m, "time_ago")),
                    title: short(&s(m, "user"), 110),
                    body: short(&s(m, "answer"), 200),
                    score: None,
                    target: false,
                })
                .collect();
            (
                trf(
                    "Últimas {} mensagem(ns) de “{}”",
                    &[&items("messages").len(), &s(r, "title")],
                ),
                rows,
            )
        }
        "search_messages" => {
            let rows = items("messages")
                .iter()
                .map(|m| Row {
                    tag: short(&s(m, "thread_title"), 40),
                    title: String::new(),
                    body: short(&s(m, "snippet"), 200),
                    score: Some(n(m, "score")),
                    target: false,
                })
                .collect();
            let scope = if s(r, "scope") == "all_threads" {
                tr("todas as threads")
            } else {
                tr("uma thread")
            };
            (
                trf("{} mensagem(ns) em {}", &[&n(r, "found"), &scope]),
                rows,
            )
        }
        "send_to_thread" => {
            let msg = s(r, "title");
            (
                trf("Enviado para “{}” (sem esperar a resposta)", &[&msg]),
                vec![],
            )
        }
        "message_context" => {
            let msgs = items("messages");
            let rows = msgs
                .iter()
                .map(|m| Row {
                    tag: format!("#{}", n(m, "position")),
                    title: short(&s(m, "user"), 110),
                    body: short(&s(m, "answer"), 160),
                    score: None,
                    target: m.get("is_target").and_then(Value::as_bool) == Some(true),
                })
                .collect();
            (trf("{} mensagem(ns) de contexto", &[&msgs.len()]), rows)
        }
        _ => (String::new(), vec![]),
    }
}

/// Cor própria de cada ferramenta (fácil de achar na lista).
fn tool_color(tool: &str) -> egui::Color32 {
    match tool {
        "search_threads" => egui::Color32::from_rgb(70, 130, 230),
        "search_messages" => egui::Color32::from_rgb(160, 100, 220),
        "send_to_thread" => egui::Color32::from_rgb(230, 120, 60),
        _ => egui::Color32::from_rgb(40, 170, 160),
    }
}

/// Cor da duração: rápido, médio, lento.
fn speed_color(ms: u64) -> egui::Color32 {
    if ms < 500 {
        egui::Color32::from_rgb(60, 180, 120)
    } else if ms < 2000 {
        egui::Color32::from_rgb(220, 160, 40)
    } else {
        egui::Color32::from_rgb(220, 70, 70)
    }
}

/// Barra horizontal preenchida até `frac` (0..1).
fn bar(ui: &mut egui::Ui, frac: f32, color: egui::Color32, width: f32, height: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, height / 2.0, color.linear_multiply(0.18));
    let mut f = rect;
    f.set_width((rect.width() * frac.clamp(0.0, 1.0)).max(height));
    ui.painter().rect_filled(f, height / 2.0, color);
}

/// Bloco de número grande com legenda (painel do topo).
fn stat(ui: &mut egui::Ui, value: &str, label: &str, color: egui::Color32) {
    let pal = ui::palette(ui.visuals().dark_mode);
    egui::Frame::new()
        .fill(pal.card)
        .stroke(egui::Stroke::new(1.0, pal.border))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_min_width(96.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(value).size(22.0).strong().color(color));
                ui.label(RichText::new(label).small().color(pal.text_weak));
            });
        });
}

impl VoiceToolsPage {
    /// Chamado pelo app só para eventos da própria sessão de voz.
    pub fn on_event(&mut self, ev: &Event) {
        let Event::VoiceTool {
            call_id,
            tool,
            args,
            phase,
            at,
            duration_ms,
            result,
            error,
            ..
        } = ev
        else {
            return;
        };
        if let Some(c) = self.calls.iter_mut().find(|c| &c.call_id == call_id) {
            c.phase = phase.clone();
            c.duration_ms = *duration_ms;
            c.result = result.clone();
            c.error = error.clone();
            return;
        }
        self.calls.insert(
            0,
            Call {
                call_id: call_id.clone(),
                tool: tool.clone(),
                args: args.clone(),
                at: *at,
                seen: web_time::Instant::now(),
                phase: phase.clone(),
                duration_ms: *duration_ms,
                result: result.clone(),
                error: error.clone(),
            },
        );
        self.calls.truncate(MAX_CALLS);
    }

    pub fn running(&self) -> usize {
        self.calls.iter().filter(|c| c.phase == "started").count()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, cx: &mut Cx) {
        let pal = ui::palette(ui.visuals().dark_mode);
        let dark = ui.visuals().dark_mode;
        ui::heading(
            ui,
            tr("Voz"),
            Some(tr("Cada ferramenta que a voz aciona para ler suas threads, ao vivo: o que buscou, quando, quanto demorou e o que voltou. A fala não aparece aqui.")),
        );
        let running = self.running();
        let done: Vec<u64> = self.calls.iter().filter_map(|c| c.duration_ms).collect();
        let avg = if done.is_empty() {
            0
        } else {
            done.iter().sum::<u64>() / done.len() as u64
        };
        let slowest = done.iter().copied().max().unwrap_or(0);
        let errors = self.calls.iter().filter(|c| c.phase == "error").count();
        // painel de números: dá para ler de longe
        ui.horizontal_wrapped(|ui| {
            let (txt, tone) = if cx.voice.session_active {
                (tr("voz ligada"), Tone::Success)
            } else {
                (tr("voz desligada"), Tone::Neutral)
            };
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(0, 10))
                .show(ui, |ui| ui::badge(ui, txt, tone));
            stat(
                ui,
                &self.calls.len().to_string(),
                tr("chamadas"),
                pal.accent,
            );
            stat(
                ui,
                &running.to_string(),
                tr("em execução"),
                if running > 0 {
                    Tone::Warning.color(dark)
                } else {
                    pal.text_weak
                },
            );
            stat(
                ui,
                &(if done.is_empty() {
                    "—".to_string()
                } else {
                    fmt_ms(avg)
                }),
                tr("tempo médio"),
                if done.is_empty() {
                    pal.text_weak
                } else {
                    speed_color(avg)
                },
            );
            stat(
                ui,
                &(if done.is_empty() {
                    "—".to_string()
                } else {
                    fmt_ms(slowest)
                }),
                tr("mais lenta"),
                if done.is_empty() {
                    pal.text_weak
                } else {
                    speed_color(slowest)
                },
            );
            if errors > 0 {
                stat(
                    ui,
                    &errors.to_string(),
                    tr("erros"),
                    Tone::Danger.color(dark),
                );
            }
            if !self.calls.is_empty() && ui.button(tr("Limpar")).clicked() {
                self.calls.clear();
            }
        });
        ui.add_space(4.0);
        if running > 0 {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        if self.calls.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                ui.label(crate::icons::MIC.rich_text().size(40.0).color(pal.text_weak));
                ui.label(RichText::new(tr("Nenhuma chamada ainda. Ligue a voz e peça para ela buscar algo nas suas threads.")).weak());
            });
            return;
        }
        let max_ms = self
            .calls
            .iter()
            .map(|c| {
                c.duration_ms
                    .unwrap_or_else(|| c.seen.elapsed().as_millis() as u64)
            })
            .max()
            .unwrap_or(1)
            .max(1);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (idx, c) in self.calls.iter().enumerate() {
                    let (tone, state) = match c.phase.as_str() {
                        "started" => (Tone::Warning, tr("em execução")),
                        "error" => (Tone::Danger, tr("erro")),
                        _ => (Tone::Success, tr("concluída")),
                    };
                    let tc = tool_color(&c.tool);
                    let ms = c
                        .duration_ms
                        .unwrap_or_else(|| c.seen.elapsed().as_millis() as u64);
                    let frame = egui::Frame::new()
                        .fill(pal.card)
                        .stroke(egui::Stroke::new(
                            if c.phase == "started" { 1.5 } else { 1.0 },
                            if c.phase == "started" {
                                tone.color(dark)
                            } else {
                                pal.border
                            },
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin {
                            left: 16,
                            right: 12,
                            top: 10,
                            bottom: 10,
                        });
                    let resp = frame
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                // ícone grande numa pastilha da cor da ferramenta
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(34.0, 34.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().circle_filled(
                                    rect.center(),
                                    17.0,
                                    tc.linear_multiply(0.22),
                                );
                                let ic = if c.tool == "message_context" {
                                    crate::icons::CHAT_BUBBLE
                                } else {
                                    crate::icons::SEARCH
                                };
                                ui.put(rect, egui::Label::new(ic.rich_text().size(18.0).color(tc)));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(tool_label(&c.tool))
                                                .strong()
                                                .size(15.0)
                                                .color(tc),
                                        );
                                        if c.phase == "started" {
                                            ui::pulse_dot(ui);
                                        }
                                        ui::badge(ui, state, tone);
                                    });
                                    ui.label(
                                        RichText::new(
                                            c.at.with_timezone(&chrono::Local)
                                                .format("%H:%M:%S")
                                                .to_string(),
                                        )
                                        .weak()
                                        .small(),
                                    );
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(fmt_ms(ms))
                                                .size(20.0)
                                                .strong()
                                                .monospace()
                                                .color(speed_color(ms)),
                                        );
                                    },
                                );
                            });
                            // barra de tempo relativa à chamada mais lenta da lista
                            bar(
                                ui,
                                ms as f32 / max_ms as f32,
                                speed_color(ms),
                                ui.available_width(),
                                5.0,
                            );
                            ui.add_space(4.0);
                            // argumentos
                            ui.horizontal_wrapped(|ui| {
                                for (k, label) in [
                                    ("query", tr("busca")),
                                    ("message", tr("mensagem enviada")),
                                    ("last", tr("últimas")),
                                    ("thread", tr("thread")),
                                    ("message_id", tr("mensagem")),
                                    ("before", tr("antes")),
                                    ("after", tr("depois")),
                                    ("limit", tr("limite")),
                                ] {
                                    if let Some(v) = c.args.get(k) {
                                        let t = match v {
                                            Value::String(s) if s.trim().is_empty() => continue,
                                            Value::String(s) => short(s, 60),
                                            other => other.to_string(),
                                        };
                                        ui::chip2(ui, label, &t, Tone::Neutral);
                                    }
                                }
                                if c.tool == "search_messages"
                                    && c.args
                                        .get("thread")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .trim()
                                        .is_empty()
                                {
                                    ui::chip2(
                                        ui,
                                        tr("escopo"),
                                        tr("todas as threads"),
                                        Tone::Warning,
                                    );
                                }
                            });
                            if let Some(e) = &c.error {
                                ui::error_text(ui, e);
                            }
                            if let Some(r) = &c.result {
                                let (head, rows) = summarize(&c.tool, r);
                                ui.add_space(2.0);
                                ui.label(RichText::new(head).strong());
                                let max_score = rows
                                    .iter()
                                    .filter_map(|r| r.score)
                                    .max()
                                    .unwrap_or(1)
                                    .max(1);
                                egui::CollapsingHeader::new(RichText::new(tr("Resultado")).small())
                                    .id_salt(("voice-call", &c.call_id))
                                    .default_open(idx == 0)
                                    .show(ui, |ui| {
                                        for row in &rows {
                                            let fill = if row.target {
                                                tc.linear_multiply(0.18)
                                            } else {
                                                pal.card_alt
                                            };
                                            egui::Frame::new()
                                                .fill(fill)
                                                .corner_radius(6.0)
                                                .inner_margin(egui::Margin::symmetric(10, 6))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        if !row.tag.is_empty() {
                                                            ui::badge(
                                                                ui,
                                                                &row.tag,
                                                                if row.target {
                                                                    Tone::Success
                                                                } else {
                                                                    Tone::Info
                                                                },
                                                            );
                                                        }
                                                        if !row.title.is_empty() {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(&row.title)
                                                                        .strong(),
                                                                )
                                                                .wrap(),
                                                            );
                                                        }
                                                        if let Some(sc) = row.score {
                                                            ui.with_layout(
                                                                egui::Layout::right_to_left(
                                                                    egui::Align::Center,
                                                                ),
                                                                |ui| {
                                                                    ui.label(
                                                                        RichText::new(
                                                                            sc.to_string(),
                                                                        )
                                                                        .small()
                                                                        .monospace()
                                                                        .color(pal.text_weak),
                                                                    );
                                                                    bar(
                                                                        ui,
                                                                        sc as f32
                                                                            / max_score as f32,
                                                                        tc,
                                                                        70.0,
                                                                        6.0,
                                                                    );
                                                                },
                                                            );
                                                        }
                                                    });
                                                    if !row.body.is_empty() {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&row.body)
                                                                    .small()
                                                                    .color(pal.text_weak),
                                                            )
                                                            .wrap(),
                                                        );
                                                    }
                                                });
                                            ui.add_space(3.0);
                                        }
                                        egui::CollapsingHeader::new(
                                            RichText::new(tr("JSON completo")).small().weak(),
                                        )
                                        .id_salt(("voice-call-json", &c.call_id))
                                        .show(ui, |ui| {
                                            let raw =
                                                serde_json::to_string_pretty(r).unwrap_or_default();
                                            ui::mono(ui, &short_multiline(&raw, 8000));
                                        });
                                    });
                            }
                        })
                        .response;
                    // faixa colorida da ferramenta na borda esquerda do cartão
                    let strip = egui::Rect::from_min_max(
                        resp.rect.left_top(),
                        egui::pos2(resp.rect.left() + 5.0, resp.rect.bottom()),
                    );
                    ui.painter().rect_filled(
                        strip,
                        egui::CornerRadius {
                            nw: 8,
                            sw: 8,
                            ne: 0,
                            se: 0,
                        },
                        tc,
                    );
                    ui.add_space(8.0);
                }
            });
    }
}

fn short_multiline(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}
