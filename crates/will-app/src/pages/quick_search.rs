//! Paleta de busca (Cmd/Ctrl+P), no estilo do VS Code: uma caixa no topo que busca, com a busca
//! inteligente, nas mensagens de **todas** as threads. Setas escolhem, Enter abre a thread já
//! na mensagem (destacada), Esc fecha. Dados: `GET /api/search/messages`.

use crate::i18n::tr;
use crate::service::{Service, Task};
use crate::ui::{self, Tone};
use egui::RichText;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use will_core::ThreadId;

/// Espera depois da última tecla antes de buscar.
const DEBOUNCE: Duration = Duration::from_millis(160);

#[derive(Default)]
pub struct QuickSearch {
    open: bool,
    query: String,
    /// Texto da última busca enviada.
    sent: Option<String>,
    edited_at: Option<web_time::Instant>,
    task: Option<Task<Value>>,
    results: Vec<Value>,
    found: u64,
    error: Option<String>,
    sel: usize,
    focus: bool,
}

/// Atalho que abre a paleta: ⌘P no macOS, Ctrl+P no Windows e no Linux (`COMMAND` do egui).
pub const SHORTCUT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::P);

/// Rótulo do atalho para a plataforma atual ("⌘P" ou "Ctrl+P").
pub fn shortcut_label(ctx: &egui::Context) -> String {
    ctx.format_shortcut(&SHORTCUT)
}

/// O que o usuário escolheu.
pub struct Pick {
    pub thread: ThreadId,
    pub turn_id: String,
    pub query: String,
}

impl QuickSearch {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.focus = true;
            self.sent = None;
            self.sel = 0;
        }
    }

    /// Desenha a paleta (se aberta) e devolve a mensagem escolhida.
    pub fn show(&mut self, ctx: &egui::Context, svc: &Arc<Service>) -> Option<Pick> {
        if !self.open {
            return None;
        }
        // resultado da busca em voo
        if let Some(t) = &self.task {
            if let Some(r) = t.take() {
                self.task = None;
                match r {
                    Ok(v) => {
                        self.results = v
                            .get("messages")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        self.found = v.get("found").and_then(Value::as_u64).unwrap_or(0);
                        self.error = None;
                        self.sel = self.sel.min(self.results.len().saturating_sub(1));
                    }
                    Err(e) => self.error = Some(e),
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        // dispara a busca quando o texto mudou e parou de mudar
        let changed = self.sent.as_deref() != Some(self.query.as_str());
        if changed && self.task.is_none() {
            let waited = self.edited_at.is_none_or(|t| t.elapsed() >= DEBOUNCE);
            if waited {
                let q = self.query.trim().to_string();
                self.sent = Some(self.query.clone());
                self.task = Some(svc.call(move |c| async move {
                    c.get_q("search/messages", &[("q", q), ("limit", "30".into())])
                        .await
                }));
            } else {
                ctx.request_repaint_after(DEBOUNCE);
            }
        }

        let (down, up, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        let n = self.results.len();
        if down && n > 0 {
            self.sel = (self.sel + 1) % n;
        }
        if up && n > 0 {
            self.sel = (self.sel + n - 1) % n;
        }
        let mut pick: Option<usize> = (enter && n > 0).then_some(self.sel);
        let mut close = esc;
        let pal = ui::palette(ctx.global_style().visuals.dark_mode);
        let modal = egui::Modal::new(egui::Id::NULL.with("quick-search")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                ui.label(
                    crate::icons::SEARCH
                        .rich_text()
                        .size(18.0)
                        .color(pal.accent),
                );
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(tr("Buscar nas mensagens de todas as threads…"))
                        .font(egui::TextStyle::Heading)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut self.focus) {
                    r.request_focus();
                }
                if r.changed() {
                    self.edited_at = Some(web_time::Instant::now());
                    self.sel = 0;
                }
            });
            ui.separator();
            if let Some(e) = &self.error {
                ui::error_text(ui, e);
            }
            if self.results.is_empty() {
                let msg = if self.task.is_some() || self.sent.is_none() {
                    tr("buscando…")
                } else {
                    tr("Nada encontrado.")
                };
                ui.label(RichText::new(msg).weak());
            } else {
                ui.label(
                    RichText::new(format!("{} / {}", self.results.len(), self.found))
                        .small()
                        .weak(),
                );
            }
            egui::ScrollArea::vertical()
                .max_height(380.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (i, m) in self.results.iter().enumerate() {
                        let selected = i == self.sel;
                        let fill = if selected {
                            pal.accent.linear_multiply(0.22)
                        } else {
                            egui::Color32::TRANSPARENT
                        };
                        let r = egui::Frame::new()
                            .fill(fill)
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let title =
                                        m.get("thread_title").and_then(Value::as_str).unwrap_or("");
                                    ui::badge(ui, title, Tone::Info);
                                    let at = m
                                        .get("at")
                                        .and_then(Value::as_str)
                                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                                        .map(|d| {
                                            d.with_timezone(&chrono::Local)
                                                .format("%d/%m %H:%M")
                                                .to_string()
                                        })
                                        .unwrap_or_default();
                                    ui.label(RichText::new(at).small().weak());
                                });
                                let snip = m.get("snippet").and_then(Value::as_str).unwrap_or("");
                                ui.add(egui::Label::new(RichText::new(snip).small()).truncate());
                            })
                            .response
                            .interact(egui::Sense::click());
                        if selected && (down || up) {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            pick = Some(i);
                        }
                    }
                });
            ui.label(
                RichText::new(format!(
                    "↑↓ {} · Enter {} · Esc {} · {} {}",
                    tr("escolhe"),
                    tr("abre"),
                    tr("fecha"),
                    shortcut_label(ui.ctx()),
                    tr("alterna")
                ))
                .small()
                .weak(),
            );
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(i) = pick {
            let m = &self.results[i];
            let thread = m
                .get("thread_id")
                .and_then(Value::as_str)
                .and_then(|s| ThreadId::parse(s).ok());
            let turn_id = m
                .get("message_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(thread) = thread {
                let query = self.query.trim().to_string();
                self.open = false;
                return Some(Pick {
                    thread,
                    turn_id,
                    query,
                });
            }
        }
        if close {
            self.open = false;
        }
        None
    }
}
