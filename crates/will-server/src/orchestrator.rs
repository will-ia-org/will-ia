//! Orquestrador: implementa ThreadHost (e BrainHost por usuário, `UserBrain`) e converte eventos do motor em estado + eventos.

use crate::app::AppState;
use async_trait::async_trait;
use secrecy::SecretString;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::Instrument;
use will_core::{
    ApprovalDecision, ApprovalId, BrainHost, ClaudeTokenInfo, EngineDelta, Event, Origin,
    ThreadHost, ThreadId, ThreadStatus, ThreadSummary, TurnId, TurnResult,
};
use will_engine::{EngineEvent, SendRequest};

/// Origem de um turno para os logs (`turn.source`), inferida sem mudar nada no
/// que é persistido: `author` vem da API/voz; sem autor, o texto do scheduler
/// tem cabeçalho fixo, o Telegram tem origem própria e o resto são ferramentas
/// (`create_thread`/`send_to_thread`) chamadas pelo MCP.
pub fn turn_source(author: Option<&str>, origin: &Origin, text: &str) -> &'static str {
    match author {
        Some(a) if a.starts_with("voz:") => "voice",
        Some(_) => "api",
        None if text.starts_with("[Agendamento ") => "schedule",
        None if matches!(origin, Origin::Telegram { .. }) => "telegram",
        None => "mcp",
    }
}

/// Decisão de aprovação no vocabulário dos logs (`approval.decision`).
fn decision_label(d: ApprovalDecision) -> &'static str {
    match d {
        ApprovalDecision::Approved => "approved",
        ApprovalDecision::Denied => "denied",
        ApprovalDecision::Timeout => "expired",
    }
}

pub struct Host {
    state: Arc<AppState>,
}

impl Host {
    pub fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }

    /// Preenche alive/pending/session_expired.
    pub fn enrich(&self, mut t: ThreadSummary) -> ThreadSummary {
        t.alive = self.state.engine.is_alive(t.id);
        t.pending = self.state.engine.pending(t.id);
        if t.alive {
            t.status = if t.pending > 0 {
                ThreadStatus::Running
            } else {
                ThreadStatus::Live
            };
        } else if t.status != ThreadStatus::Archived && t.status != ThreadStatus::Error {
            t.status = ThreadStatus::Idle;
        }
        t.session_expired = match (&t.claude_session_id, self.state.kb_path()) {
            (Some(sid), Some(kb)) if !t.alive => will_core::paths::claude_transcript_path(&kb, sid)
                .map(|p| !p.exists())
                .unwrap_or(false),
            _ => false,
        };
        t
    }

    pub async fn active_token(&self) -> Option<SecretString> {
        let r = self
            .state
            .settings
            .read()
            .engine
            .tokens
            .iter()
            .find(|t| t.active)
            .map(|t| t.secret_ref.clone())?;
        self.state.secrets.get(&r).await.ok().flatten()
    }

    /// O que é próprio da thread na hora de subir o `claude`: env (bearer MCP,
    /// canal), o prompt dela e a impressão digital do prompt da sessão salva.
    pub async fn thread_spec_for(&self, t: &ThreadSummary) -> will_engine::ThreadSpec {
        let token = if self.state.settings.read().mcp.enabled {
            Some(self.state.tokens.issue(t.id, t.origin.clone()))
        } else {
            None
        };
        will_engine::ThreadSpec {
            env: crate::engine_cfg::thread_env(t.id, &t.origin, token),
            prompt: t.prompt.clone().unwrap_or_default(),
            born_prompt_hash: t.session_prompt_hash.clone(),
        }
    }

    /// Últimas `count` mensagens (turnos) de uma thread, da mais recente para a mais antiga.
    pub async fn last_messages(
        &self,
        thread: &str,
        count: usize,
        max_chars: usize,
    ) -> Result<serde_json::Value, String> {
        let t = self.resolve_thread(thread).await?;
        let total = self
            .state
            .storage
            .count_turns(t.id)
            .await
            .map_err(|e| e.to_string())?;
        let mut turns = self
            .state
            .storage
            .list_turns_page(t.id, count as i64, 0)
            .await
            .map_err(|e| e.to_string())?;
        turns.reverse();
        let cut = |s: &str| -> String {
            let s = s.trim();
            if s.chars().count() <= max_chars {
                s.to_string()
            } else {
                format!(
                    "{}… [cortado]",
                    s.chars().take(max_chars).collect::<String>()
                )
            }
        };
        let now = chrono::Utc::now();
        let items: Vec<serde_json::Value> = turns
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let running = r.finished_at.is_none();
                let answer = r.result_text.clone().unwrap_or_default();
                serde_json::json!({
                    "n": i + 1,
                    "message_id": r.id.to_string(),
                    "at": r.started_at.to_rfc3339(),
                    "time_ago": will_core::search::time_ago(r.started_at, now),
                    "user": cut(&r.prompt),
                    "answer": if running && answer.is_empty() { "(o agente ainda está respondendo)".to_string() } else { cut(&answer) },
                    "snippet": cut(&answer).chars().take(200).collect::<String>(),
                    "still_working": running,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "scope": "last_messages",
            "order": "da mais recente (n=1) para a mais antiga",
            "thread_id": t.id.to_string(),
            "title": t.title.clone().unwrap_or_default(),
            "total_messages": total,
            "returned": items.len(),
            "messages": items,
            "next_step_hint": "opcional: para ver o entorno de uma delas, chame message_context com este thread_id e o message_id",
        }))
    }

    pub async fn search_messages(
        &self,
        thread: &str,
        query: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        use will_core::search::{search_any, snippet};
        let scoped = !thread.trim().is_empty();
        // Uma thread (a pedida) ou todas as não arquivadas (as 60 mais recentes, com teto de
        // turnos por thread para a busca global continuar rápida).
        let threads: Vec<ThreadSummary> = if scoped {
            vec![self.resolve_thread(thread).await?]
        } else {
            let mut all = self.list_threads().await?;
            all.retain(|t| t.status != ThreadStatus::Archived);
            all.sort_by_key(|t| std::cmp::Reverse(t.last_activity_at));
            all.truncate(60);
            all
        };
        let per_thread: i64 = if scoped { 2000 } else { 600 };
        let query = query.trim();
        let mut ranked: Vec<(i32, i64, serde_json::Value)> = Vec::new();
        let mut total_messages = 0usize;
        for t in &threads {
            let turns = self
                .state
                .storage
                .list_turns(t.id, per_thread)
                .await
                .map_err(|e| e.to_string())?;
            total_messages += turns.len();
            let title = t.title.clone().unwrap_or_else(|| "(sem título)".into());
            for (i, r) in turns.iter().enumerate() {
                let answer = r.result_text.clone().unwrap_or_default();
                let (mut score, mut who, mut text, mut hits): (
                    i32,
                    &str,
                    String,
                    std::collections::HashSet<usize>,
                ) = (0, "", String::new(), Default::default());
                if query.is_empty() {
                    (who, text) = ("answer", answer.clone());
                } else {
                    for (w, tx) in [("user", &r.prompt), ("answer", &answer)] {
                        if let Some((sc, h)) = search_any(query, tx) {
                            if sc > score {
                                (score, who, text, hits) = (sc, w, tx.clone(), h);
                            }
                        }
                    }
                    if who.is_empty() {
                        continue;
                    }
                }
                ranked.push((
                    score,
                    r.started_at.timestamp(),
                    serde_json::json!({
                        "thread_id": t.id.to_string(),
                        "thread_title": title,
                        "message_id": r.id.to_string(),
                        "position": i + 1,
                        "at": r.started_at.to_rfc3339(),
                    "time_ago": will_core::search::time_ago(r.started_at, chrono::Utc::now()),
                        "matched_in": who,
                        "score": score,
                        "snippet": if query.is_empty() { text.chars().take(240).collect::<String>() } else { snippet(&text, &hits, 160) },
                        "next_step_hint": "opcional: para entender o que se falava em volta, chame message_context com este thread_id e message_id",
                    }),
                ));
            }
        }
        // Ordem das mensagens: por faixas de relevância. Uma faixa junta o que pesa quase igual
        // (até 20% abaixo do topo da faixa); dentro dela, a mais recente primeiro. Assim, com
        // pesos parecidos, as conversas recentes vêm antes das antigas, sem um resultado fraco
        // passar na frente de um forte só por ser novo.
        ranked.sort_by_key(|(sc, at, _)| (std::cmp::Reverse(*sc), std::cmp::Reverse(*at)));
        let mut banded: Vec<(i32, i64, serde_json::Value)> = Vec::with_capacity(ranked.len());
        while !ranked.is_empty() {
            let floor = ranked[0].0.max(1) * 8 / 10;
            let end = ranked.iter().take_while(|r| r.0 >= floor).count().max(1);
            let mut band: Vec<_> = ranked.drain(..end).collect();
            band.sort_by_key(|(sc, at, _)| (std::cmp::Reverse(*at), std::cmp::Reverse(*sc)));
            banded.extend(band);
        }
        let ranked = banded;
        let found = ranked.len();
        let items: Vec<serde_json::Value> = ranked.into_iter().take(limit).map(|x| x.2).collect();
        let mut out = serde_json::json!({
            "ranking": "faixas de relevância (pesos até 20% próximos do topo); dentro de cada faixa, a mais recente primeiro",
            "scope": if scoped { "thread" } else { "all_threads" },
            "threads_searched": threads.len(),
            "total_messages": total_messages,
            "found": found,
            "messages": items,
        });
        if scoped {
            out["thread_id"] = threads[0].id.to_string().into();
            out["title"] = threads[0].title.clone().unwrap_or_default().into();
            out["expand_search_hint"] = "opcional: se o resultado não foi satisfatório, chame search_messages de novo SEM o parâmetro `thread` para buscar em todas as threads (cada mensagem volta com o nome da sua thread)".into();
        }
        Ok(out)
    }

    /// Encontra uma thread por id (prefixo) ou por título (contém, sem diferenciar
    /// maiúsculas). Ambíguo → erro listando as candidatas.
    pub async fn resolve_thread(&self, query: &str) -> Result<ThreadSummary, String> {
        let q = query.trim().to_lowercase();
        let all = self.list_threads().await?;
        let live: Vec<&ThreadSummary> = all
            .iter()
            .filter(|t| t.status != ThreadStatus::Archived)
            .collect();
        if let Some(t) = live
            .iter()
            .find(|t| t.id.to_string().to_lowercase().starts_with(&q))
        {
            return Ok((*t).clone());
        }
        // título exato (sem diferenciar maiúsculas) ganha da busca parcial; se
        // houver mais de um exato (ex.: várias "Voz"), fica com o mais recente.
        let mut exact: Vec<&&ThreadSummary> = live
            .iter()
            .filter(|t| {
                t.title
                    .as_deref()
                    .map(|x| x.trim().to_lowercase() == q)
                    .unwrap_or(false)
            })
            .collect();
        if !exact.is_empty() {
            exact.sort_by_key(|t| std::cmp::Reverse(t.last_activity_at));
            return Ok((*exact[0]).clone());
        }
        let by_title: Vec<&&ThreadSummary> = live
            .iter()
            .filter(|t| {
                t.title
                    .as_deref()
                    .map(|x| x.to_lowercase().contains(&q))
                    .unwrap_or(false)
            })
            .collect();
        match by_title.len() {
            1 => Ok((*by_title[0]).clone()),
            0 => Err(format!(
                "nenhuma thread com id ou título contendo '{query}'"
            )),
            _ => Err(format!(
                "mais de uma thread combina com '{query}': {}",
                by_title
                    .iter()
                    .map(|t| format!(
                        "{} ({})",
                        t.title.clone().unwrap_or_default(),
                        &t.id.to_string()[..8]
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }

    /// Título da thread de voz de um usuário ("Voz" para o token local).
    pub fn voice_title(user: &str) -> String {
        if user == "local" {
            "Voz".into()
        } else {
            format!("Voz · {user}")
        }
    }

    /// Thread de voz do usuário: a corrente, senão a última de origem `realtime`
    /// com o título dele, senão uma nova.
    pub async fn voice_thread_for(
        &self,
        user: &str,
        new_thread: bool,
        title: Option<&str>,
    ) -> Result<ThreadSummary, String> {
        if !new_thread {
            let current = self.state.voice_threads.read().get(user).copied();
            if let Some(id) = current {
                if let Ok(t) = self.state.storage.get_thread(id).await {
                    return Ok(self.enrich(t));
                }
            }
            let wanted = Self::voice_title(user);
            if let Ok(list) = self.state.storage.list_threads(false).await {
                if let Some(t) = list
                    .into_iter()
                    .filter(|t| t.origin == Origin::Realtime)
                    .filter(|t| {
                        t.title.as_deref() == Some(wanted.as_str())
                            || (user == "local" && t.title.is_none())
                    })
                    .max_by_key(|t| t.last_activity_at)
                {
                    self.state
                        .voice_threads
                        .write()
                        .insert(user.to_string(), t.id);
                    return Ok(self.enrich(t));
                }
            }
        }
        let title = title
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .unwrap_or_else(|| Self::voice_title(user));
        let t = self
            .state
            .storage
            .create_thread(&Origin::Realtime, Some(&title))
            .await
            .map_err(|e| {
                tracing::error!(user, error = %e, "falha ao criar thread de voz");
                e.to_string()
            })?;
        tracing::info!(thread_id = %t.id, user, "thread de voz criada");
        self.state
            .bus
            .emit(Event::ThreadCreated { thread: t.clone() });
        self.state
            .voice_threads
            .write()
            .insert(user.to_string(), t.id);
        Ok(self.enrich(t))
    }
}

#[async_trait]
impl ThreadHost for Host {
    async fn ensure_thread(
        &self,
        origin: &Origin,
        title: Option<&str>,
    ) -> Result<ThreadSummary, String> {
        if *origin != Origin::Ui {
            if let Some(t) = self
                .state
                .storage
                .find_thread_by_origin(origin)
                .await
                .map_err(|e| e.to_string())?
            {
                return Ok(self.enrich(t));
            }
        }
        // espelho app ↔ Telegram: thread do app nasce como tópico do fórum
        // (se o módulo está no ar e o fórum validado); senão vive só no app.
        let mirrored = if *origin == Origin::Ui {
            self.mirror_create(title).await
        } else {
            None
        };
        let origin = mirrored.as_ref().unwrap_or(origin);
        let t = self
            .state
            .storage
            .create_thread(origin, title)
            .await
            .map_err(|e| {
                tracing::error!(channel = origin.kind().as_str(), error = %e, "falha ao criar thread");
                e.to_string()
            })?;
        tracing::info!(thread_id = %t.id, channel = origin.kind().as_str(), titled = title.is_some(), "thread criada");
        self.state
            .bus
            .emit(Event::ThreadCreated { thread: t.clone() });
        Ok(t)
    }

    async fn get_thread(&self, thread: ThreadId) -> Result<ThreadSummary, String> {
        self.state
            .storage
            .get_thread(thread)
            .await
            .map(|t| self.enrich(t))
            .map_err(|e| e.to_string())
    }

    async fn list_threads(&self) -> Result<Vec<ThreadSummary>, String> {
        Ok(self
            .state
            .storage
            .list_threads(false)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|t| self.enrich(t))
            .collect())
    }

    async fn send_message_with(
        &self,
        thread: ThreadId,
        text: &str,
        attachments: &[will_core::Attachment],
    ) -> Result<TurnId, String> {
        self.send_message_from(thread, text, attachments, None)
            .await
    }

    async fn create_questionnaire(
        &self,
        thread: ThreadId,
        spec: &will_core::questionnaire::QuestionnaireSpec,
    ) -> Result<String, String> {
        self.state
            .storage
            .get_thread(thread)
            .await
            .map_err(|_| "thread não encontrada".to_string())?;
        let id = self
            .state
            .storage
            .insert_questionnaire(thread, spec)
            .await
            .map_err(|e| e.to_string())?;
        self.state
            .bus
            .emit(Event::QuestionnaireChanged { thread_id: thread });
        Ok(id)
    }

    async fn send_message_from(
        &self,
        thread: ThreadId,
        text: &str,
        attachments: &[will_core::Attachment],
        author: Option<&str>,
    ) -> Result<TurnId, String> {
        let t = match self.state.storage.get_thread(thread).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(thread_id = %thread, error = %e, "mensagem para thread inexistente");
                return Err("thread não encontrada".to_string());
            }
        };
        let source = turn_source(author, &t.origin, text);
        let span = tracing::info_span!(
            "turn",
            thread_id = %thread,
            turn_id = tracing::field::Empty,
            source,
            channel = t.origin.kind().as_str()
        );
        async {
        if self.state.kb_path().map(|p| !p.is_dir()).unwrap_or(true) {
            tracing::warn!("mensagem recusada: base de conhecimento não configurada");
            return Err(
                "Configure a pasta da base de conhecimento antes de conversar com o cérebro."
                    .into(),
            );
        }
        if self.active_token().await.is_none() {
            tracing::warn!("mensagem recusada: nenhum token do Claude ativo");
            return Err("Nenhum token do Claude ativo. Cadastre e ative um token em Configurações → Motor Claude.".into());
        }
        // Primeira mensagem de uma thread sem assunto: o título vira o pedido.
        let first_message = self
            .state
            .storage
            .first_turn_prompt(thread)
            .await
            .map(|p| p.is_none())
            .unwrap_or(false);
        let turn_id = self
            .state
            .storage
            .start_turn_by(thread, text, attachments, author)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "falha ao registrar o turno no banco");
                e.to_string()
            })?;
        tracing::Span::current().record("turn_id", tracing::field::display(turn_id));
        tracing::info!(
            author = author.unwrap_or(""),
            chars = text.chars().count(),
            attachments = attachments.len(),
            first_message,
            resume = t.claude_session_id.is_some(),
            "turno aberto: mensagem aceita para a thread"
        );
        if first_message && will_core::is_placeholder_title(t.title.as_deref()) {
            // título a partir do que o usuário escreveu, sem a nota de anexo
            let (clean, _) = will_core::split_attachment_notes(text);
            let title = will_core::derive_title(if clean.is_empty() { text } else { &clean });
            match self.state.storage.rename_thread(thread, &title).await {
                Ok(()) => {
                    tracing::debug!("thread intitulada pelo primeiro pedido");
                    // só renomeia o tópico se ele ainda é "Nova thread" (não
                    // sobrescreve o nome dado pelo usuário no Telegram)
                    self.mirror_rename(&t.origin, &title, true).await;
                    emit_thread_updated(&self.state, thread).await;
                }
                Err(e) => tracing::warn!(error = %e, "não renomeou a thread pelo primeiro pedido"),
            }
        }
        let spec = self.thread_spec_for(&t).await;
        self.state
            .engine
            .send(
                thread,
                t.claude_session_id.clone(),
                spec,
                SendRequest {
                    turn_id,
                    text: text.to_string(),
                    source: source.to_string(),
                },
            )
            .map_err(|e| {
                tracing::error!(error = %e, "motor recusou a mensagem");
                e.to_string()
            })?;
        if let Err(e) = self.state.storage.touch_thread(thread).await {
            tracing::debug!(error = %e, "touch_thread falhou");
        }
        Ok(turn_id)
        }
        .instrument(span)
        .await
    }

    async fn revive_thread(
        &self,
        origin: &Origin,
        title: Option<&str>,
        claude_session_id: Option<&str>,
    ) -> Result<ThreadSummary, String> {
        // Thread nova "do app" (trigger/agendamento sem thread dona) nasce como
        // tópico do fórum, igual à criada pela UI; a origem do Telegram/voz é
        // reaproveitada como veio. As mensagens entregues nela continuam sem
        // eco no tópico (espelho unidirecional): o tópico existe para o agente
        // poder responder lá quando o prompt mandar.
        let mirrored = if *origin == Origin::Ui {
            self.mirror_create(title).await
        } else {
            None
        };
        let origin = mirrored.as_ref().unwrap_or(origin);
        let t = self
            .state
            .storage
            .create_thread(origin, title)
            .await
            .map_err(|e| {
                tracing::error!(channel = origin.kind().as_str(), error = %e, "falha ao recriar thread");
                e.to_string()
            })?;
        if let Some(sid) = claude_session_id {
            self.state
                .storage
                .set_thread_session(t.id, Some(sid))
                .await
                .map_err(|e| {
                    tracing::error!(thread_id = %t.id, error = %e, "falha ao gravar a sessão na thread recriada");
                    e.to_string()
                })?;
        }
        let t = self
            .state
            .storage
            .get_thread(t.id)
            .await
            .map_err(|e| e.to_string())?;
        let t = self.enrich(t);
        tracing::info!(
            thread_id = %t.id,
            channel = origin.kind().as_str(),
            with_session = claude_session_id.is_some(),
            "thread recriada (revive)"
        );
        self.state
            .bus
            .emit(Event::ThreadCreated { thread: t.clone() });
        Ok(t)
    }

    async fn restart_thread(&self, thread: ThreadId) -> Result<(), String> {
        tracing::info!(thread_id = %thread, "restart da thread pedido pelo usuário");
        self.state.engine.restart(thread, "pedido do usuário");
        Ok(())
    }

    async fn reset_thread(&self, thread: ThreadId) -> Result<(), String> {
        tracing::info!(thread_id = %thread, "reset da thread: sessão do claude esquecida");
        self.state.engine.reset(thread);
        self.state
            .storage
            .set_thread_session(thread, None)
            .await
            .map_err(|e| {
                tracing::error!(thread_id = %thread, error = %e, "reset: falha ao limpar a sessão no banco");
                e.to_string()
            })?;
        if let Ok(t) = self.state.storage.get_thread(thread).await {
            self.state.bus.emit(Event::ThreadUpdated {
                thread: self.enrich(t),
            });
        }
        Ok(())
    }

    async fn interrupt_thread(&self, thread: ThreadId) -> Result<(), String> {
        tracing::info!(thread_id = %thread, pending = self.state.engine.pending(thread), "interrupção pedida");
        self.state.engine.interrupt(thread);
        Ok(())
    }

    async fn delete_thread(&self, thread: ThreadId, purge_transcript: bool) -> Result<(), String> {
        let t = self.state.storage.get_thread(thread).await.ok();
        tracing::info!(thread_id = %thread, purge_transcript, alive = self.state.engine.is_alive(thread), "apagando thread");
        self.state.engine.forget(thread).await;
        self.state.tokens.revoke_thread(thread);
        if purge_transcript {
            if let (Some(t), Some(kb)) = (&t, self.state.kb_path()) {
                if let Some(sid) = &t.claude_session_id {
                    if let Some(p) = will_core::paths::claude_transcript_path(&kb, sid) {
                        if let Err(e) = std::fs::remove_file(&p) {
                            tracing::debug!(thread_id = %thread, error = %e, "transcrição não removida");
                        }
                    }
                }
            }
        }
        if let Some(t) = &t {
            self.mirror_delete(&t.origin).await;
        }
        self.state
            .storage
            .delete_thread(thread)
            .await
            .map_err(|e| {
                tracing::error!(thread_id = %thread, error = %e, "falha ao apagar a thread no banco");
                e.to_string()
            })?;
        self.state
            .bus
            .emit(Event::ThreadDeleted { thread_id: thread });
        Ok(())
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.state.bus.subscribe()
    }

    fn claude_tokens(&self) -> Vec<ClaudeTokenInfo> {
        self.state
            .settings
            .read()
            .engine
            .tokens
            .iter()
            .map(|t| ClaudeTokenInfo {
                id: t.id.clone(),
                label: t.label.clone(),
                active: t.active,
                status: t.status.clone(),
                masked: String::new(),
            })
            .collect()
    }

    async fn switch_claude_token(&self, id: &str) -> Result<usize, String> {
        crate::modules::activate_token(&self.state, id).await
    }

    fn decide_approval(&self, id: ApprovalId, decision: ApprovalDecision, via: &str) -> bool {
        let pending = self
            .state
            .approvals
            .pending()
            .into_iter()
            .find(|r| r.id == id);
        let span = tracing::info_span!(
            "approval",
            approval_id = %id,
            tool = pending.as_ref().map(|r| r.tool.as_str()).unwrap_or(""),
            thread_id = pending
                .as_ref()
                .and_then(|r| r.thread_id)
                .map(|t| t.to_string())
                .unwrap_or_default(),
            decision = decision_label(decision)
        );
        let _entered = span.entered();
        let ok = self.state.approvals.decide(id, decision, via);
        if ok {
            tracing::info!(via, "aprovação decidida");
            let st = self.state.clone();
            let via = via.to_string();
            tokio::spawn(async move {
                if let Err(e) = st
                    .storage
                    .record_approval_decision(id, decision, &via)
                    .await
                {
                    tracing::warn!(approval_id = %id, error = %e, "decisão de aprovação não gravada");
                }
            });
        } else {
            tracing::warn!(via, "decisão ignorada: pedido não está mais pendente");
        }
        ok
    }

    fn uptime_secs(&self) -> u64 {
        self.state.started_at.elapsed().as_secs()
    }
}

/// Cérebro visto por uma sessão de voz de **um** usuário: cada um tem a sua
/// thread de voz, mas as threads são compartilhadas (`docs/26`, etapa 6).
pub struct UserBrain {
    pub host: Arc<Host>,
    pub user: String,
}

#[async_trait]
impl BrainHost for UserBrain {
    async fn search_threads(&self, query: &str, limit: usize) -> Result<serde_json::Value, String> {
        use will_core::search::search_any;
        let mut list = self.host.list_threads().await?;
        list.retain(|t| t.status != ThreadStatus::Archived);
        let query = query.trim();
        let mut ranked: Vec<(i32, &ThreadSummary)> = list
            .iter()
            .filter_map(|t| {
                if query.is_empty() {
                    return Some((0, t));
                }
                let title = t.title.clone().unwrap_or_default();
                let a = search_any(query, &title).map(|(s, _)| s * 3 / 2);
                let b = search_any(query, t.summary.as_deref().unwrap_or("")).map(|(s, _)| s);
                (a.is_some() || b.is_some()).then(|| (a.unwrap_or(0) + b.unwrap_or(0), t))
            })
            .collect();
        ranked.sort_by_key(|(s, t)| (std::cmp::Reverse(*s), std::cmp::Reverse(t.last_activity_at)));
        let found = ranked.len();
        let items: Vec<serde_json::Value> = ranked
            .into_iter()
            .take(limit)
            .map(|(score, t)| {
                serde_json::json!({
                    "thread_id": t.id.to_string(),
                    "title": t.title.clone().unwrap_or_else(|| "(sem título)".into()),
                    "summary": t.summary.clone().unwrap_or_default(),
                    "score": score,
                    "last_activity": t.last_activity_at.to_rfc3339(),
                    "time_ago": will_core::search::time_ago(t.last_activity_at, chrono::Utc::now()),
                    "working": t.pending > 0,
                    "next_step_hint": "opcional: para ver o que foi dito nesta thread, chame search_messages com este thread_id e uma frase de busca",
                })
            })
            .collect();
        Ok(serde_json::json!({"found": found, "threads": items}))
    }

    async fn search_messages(
        &self,
        thread: &str,
        query: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String> {
        self.host.search_messages(thread, query, limit).await
    }

    async fn last_messages(
        &self,
        thread: &str,
        count: usize,
        max_chars: usize,
    ) -> Result<serde_json::Value, String> {
        self.host.last_messages(thread, count, max_chars).await
    }

    async fn send_to_thread(
        &self,
        thread: &str,
        message: &str,
    ) -> Result<serde_json::Value, String> {
        let t = self.host.resolve_thread(thread).await?;
        let author = format!("voz:{}", self.user);
        let turn_id = self
            .host
            .send_message_from(t.id, message, &[], Some(&author))
            .await?;
        tracing::info!(thread_id = %t.id, user = %self.user, "voz: mensagem enviada à thread (sem esperar a resposta)");
        Ok(serde_json::json!({
            "sent": true,
            "thread_id": t.id.to_string(),
            "title": t.title.clone().unwrap_or_default(),
            "turn_id": turn_id.to_string(),
            "note": "enviado; o agente da thread vai responder em segundo plano. Diga ao usuário que enviou e NÃO espere: quando ele pedir, leia a resposta com search_messages (thread + last).",
        }))
    }

    async fn message_context(
        &self,
        thread: &str,
        message_id: &str,
        before: usize,
        after: usize,
        max_chars: usize,
    ) -> Result<serde_json::Value, String> {
        let t = self.host.resolve_thread(thread).await?;
        let turns = self
            .host
            .state
            .storage
            .list_turns(t.id, 2000)
            .await
            .map_err(|e| e.to_string())?;
        let q = message_id.trim().to_lowercase();
        let Some(idx) = turns
            .iter()
            .position(|r| r.id.to_string().to_lowercase().starts_with(&q))
        else {
            return Err(format!("mensagem {message_id} não encontrada nesta thread"));
        };
        let from = idx.saturating_sub(before);
        let to = (idx + after + 1).min(turns.len());
        let cut = |s: &str| -> String {
            let s = s.trim();
            if s.chars().count() <= max_chars {
                s.to_string()
            } else {
                format!(
                    "{}… [cortado]",
                    s.chars().take(max_chars).collect::<String>()
                )
            }
        };
        let items: Vec<serde_json::Value> = turns[from..to]
            .iter()
            .enumerate()
            .map(|(k, r)| {
                serde_json::json!({
                    "message_id": r.id.to_string(),
                    "position": from + k + 1,
                    "is_target": from + k == idx,
                    "at": r.started_at.to_rfc3339(),
                    "time_ago": will_core::search::time_ago(r.started_at, chrono::Utc::now()),
                    "author": r.author.clone().unwrap_or_default(),
                    "user": cut(&r.prompt),
                    "answer": r.result_text.as_deref().map(cut).unwrap_or_else(|| if r.finished_at.is_none() { "(ainda respondendo)".into() } else { String::new() }),
                })
            })
            .collect();
        Ok(serde_json::json!({
            "thread_id": t.id.to_string(),
            "title": t.title.clone().unwrap_or_default(),
            "total_messages": turns.len(),
            "earlier_not_shown": from,
            "later_not_shown": turns.len() - to,
            "messages": items,
        }))
    }
    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.host.state.bus.subscribe()
    }
}

// ---------- espelho app ↔ tópicos do Telegram ----------

impl Host {
    #[cfg(feature = "telegram")]
    async fn telegram_mirror(&self) -> Option<Arc<will_telegram::TelegramModule>> {
        let m = self.state.telegram.read().await.clone()?;
        if m.settings_mirror_threads() {
            Some(m)
        } else {
            None
        }
    }

    /// Cria o tópico no fórum para uma thread nova do app; `None` = sem espelho
    /// (módulo parado, fórum não configurado/validado ou API falhou).
    async fn mirror_create(&self, title: Option<&str>) -> Option<Origin> {
        #[cfg(feature = "telegram")]
        {
            let m = self.telegram_mirror().await?;
            if !m.mirror_ready() {
                return None;
            }
            match m.mirror_create(title).await {
                Ok(o) => Some(o),
                Err(e) => {
                    tracing::warn!(error = %e, "espelho: tópico não criado; thread fica só no app");
                    None
                }
            }
        }
        #[cfg(not(feature = "telegram"))]
        {
            let _ = title;
            None
        }
    }

    async fn mirror_rename(&self, origin: &Origin, title: &str, only_placeholder: bool) {
        #[cfg(feature = "telegram")]
        {
            if let Some(m) = self.telegram_mirror().await {
                if let Err(e) = m.mirror_rename(origin, title, only_placeholder).await {
                    tracing::warn!(error = %e, "espelho: tópico não renomeado");
                }
            }
        }
        #[cfg(not(feature = "telegram"))]
        {
            let _ = (origin, title, only_placeholder);
        }
    }

    async fn mirror_delete(&self, origin: &Origin) {
        #[cfg(feature = "telegram")]
        {
            if let Some(m) = self.telegram_mirror().await {
                if let Err(e) = m.mirror_delete(origin).await {
                    tracing::warn!(error = %e, "espelho: tópico não apagado; apague na mão no Telegram");
                }
            }
        }
        #[cfg(not(feature = "telegram"))]
        {
            let _ = origin;
        }
    }

    /// Renomeia a thread (banco + tópico do Telegram, se houver) e avisa a UI.
    pub async fn rename_thread(&self, thread: ThreadId, title: &str) -> Result<(), String> {
        let t = self
            .state
            .storage
            .get_thread(thread)
            .await
            .map_err(|e| e.to_string())?;
        self.state
            .storage
            .rename_thread(thread, title)
            .await
            .map_err(|e| e.to_string())?;
        self.mirror_rename(&t.origin, title, false).await;
        emit_thread_updated(&self.state, thread).await;
        Ok(())
    }

    /// Marca a thread como lida (zera o badge de não lidas no app).
    pub async fn mark_thread_read(&self, thread: ThreadId) -> Result<(), String> {
        self.state
            .storage
            .mark_thread_read(thread)
            .await
            .map_err(|e| e.to_string())?;
        emit_thread_updated(&self.state, thread).await;
        Ok(())
    }

    /// Define (ou remove, com texto vazio) o prompt próprio da thread. Se o
    /// processo dela está vivo, sai assim que ficar livre e volta com o texto novo.
    pub async fn set_thread_prompt(&self, thread: ThreadId, prompt: &str) -> Result<(), String> {
        let prompt = prompt.trim();
        let chars = prompt.chars().count();
        if chars > will_core::thread::THREAD_PROMPT_MAX_CHARS {
            return Err(format!(
                "prompt da thread muito longo: {chars} caracteres (máximo {})",
                will_core::thread::THREAD_PROMPT_MAX_CHARS
            ));
        }
        self.state
            .storage
            .set_thread_prompt(thread, Some(prompt))
            .await
            .map_err(|e| e.to_string())?;
        self.state.engine.set_thread_prompt(thread, prompt);
        tracing::info!(thread_id = %thread, chars, "prompt da thread alterado pelo usuário");
        emit_thread_updated(&self.state, thread).await;
        Ok(())
    }

    /// Botão "Sincronizar" das configurações do Telegram: cria um tópico no
    /// fórum para cada thread do app (origem `ui`, não arquivada) e troca a
    /// origem dela para o tópico. Devolve `{ created, failed, skipped }`.
    pub async fn sync_threads_to_telegram(&self) -> Result<serde_json::Value, String> {
        #[cfg(feature = "telegram")]
        {
            let m = self
                .telegram_mirror()
                .await
                .ok_or("módulo Telegram parado ou espelho desligado")?;
            let st = m.forum_state();
            if !m.mirror_ready() {
                return Err(st.error.unwrap_or_else(|| "fórum não validado".into()));
            }
            let all = self
                .state
                .storage
                .list_threads(false)
                .await
                .map_err(|e| e.to_string())?;
            let (mut created, mut failed, mut skipped) = (0u32, 0u32, 0u32);
            let mut errors: Vec<String> = Vec::new();
            for t in all {
                if t.origin != Origin::Ui {
                    skipped += 1;
                    continue;
                }
                let title = t
                    .title
                    .clone()
                    .filter(|x| !will_core::is_placeholder_title(Some(x)));
                match m.mirror_create(title.as_deref()).await {
                    Ok(origin) => {
                        if let Err(e) = self.state.storage.set_thread_origin(t.id, &origin).await {
                            tracing::warn!(thread_id = %t.id, error = %e, "sincronizar: origem não gravada");
                            failed += 1;
                            errors.push(format!("{}: {e}", t.id));
                            continue;
                        }
                        created += 1;
                        tracing::info!(thread_id = %t.id, origin = ?origin, "thread do app espelhada no Telegram");
                        emit_thread_updated(&self.state, t.id).await;
                    }
                    Err(e) => {
                        failed += 1;
                        tracing::warn!(thread_id = %t.id, error = %e, "sincronizar: tópico não criado");
                        errors.push(format!(
                            "{}: {e}",
                            title.unwrap_or_else(|| t.id.to_string())
                        ));
                        // flood control do Telegram: para na primeira falha de API
                        if e.contains("Retry") || e.contains("Too Many") {
                            break;
                        }
                    }
                }
            }
            Ok(serde_json::json!({
                "created": created,
                "failed": failed,
                "skipped": skipped,
                "errors": errors,
                "forum": st.chat_title,
            }))
        }
        #[cfg(not(feature = "telegram"))]
        {
            Err("módulo Telegram não compilado".into())
        }
    }
}

/// Dá assunto às threads antigas que ficaram com título genérico ("Voz", vazio)
/// usando o primeiro pedido de cada uma. Roda na subida; é idempotente.
pub async fn retitle_placeholder_threads(state: &AppState) {
    let Ok(all) = state.storage.list_threads(true).await else {
        return;
    };
    for t in all {
        if !will_core::is_placeholder_title(t.title.as_deref()) {
            continue;
        }
        let Ok(Some(prompt)) = state.storage.first_turn_prompt(t.id).await else {
            continue;
        };
        let title = will_core::derive_title(&prompt);
        if state.storage.rename_thread(t.id, &title).await.is_ok() {
            tracing::info!(thread = %t.id, %title, "thread renomeada pelo primeiro pedido");
        }
    }
}

/// Resumo automático da thread (`engine.thread_summary`): quando há
/// `every_turns` turnos concluídos desde o último resumo, pede a um modelo de
/// chat da OpenAI (chave do módulo de voz) um resumo curto dos últimos turnos,
/// guarda em `threads.summary` e avisa a UI (`ThreadUpdated`). Roda em segundo
/// plano, sem segurar o laço de eventos; falhas só vão para o log.
fn maybe_summarize_thread(state: Arc<AppState>, thread: ThreadId) {
    tokio::spawn(async move {
        let cfg = state.settings().engine.thread_summary;
        if !cfg.enabled {
            return;
        }
        let every = i64::from(cfg.every_turns.max(1));
        let (done, at) = match state.storage.thread_summary_progress(thread).await {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!(%thread, error = %e, "resumo da thread: progresso indisponível");
                return;
            }
        };
        if done < every || done - at < every {
            return;
        }
        let Some(key) = crate::modules::openai_key(&state).await else {
            tracing::debug!(%thread, "resumo da thread: sem chave da OpenAI (Configurações → Voz)");
            return;
        };
        // Reserva a janela antes de chamar a API: outro turno terminando em
        // paralelo não dispara um segundo resumo; falha espera a próxima janela.
        let _ = state.storage.set_thread_summary(thread, None, done).await;
        let turns = match state.storage.list_turns(thread, every).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(%thread, error = %e, "resumo da thread: turnos indisponíveis");
                return;
            }
        };
        let transcript = thread_transcript(&turns);
        if transcript.trim().is_empty() {
            return;
        }
        let ai = will_realtime::openai::OpenAi::new(key);
        let sum = match ai
            .chat_summary(&transcript, &cfg.model, &cfg.prompt, 12_000)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(%thread, error = %e, "resumo da thread: OpenAI falhou");
                return;
            }
        };
        let text = clip_summary(&sum.script, cfg.max_chars);
        if text.is_empty() {
            return;
        }
        if let Err(e) = state
            .storage
            .set_thread_summary(thread, Some(&text), done)
            .await
        {
            tracing::warn!(%thread, error = %e, "resumo da thread: não gravou");
            return;
        }
        let usd = sum.usd();
        let rec = will_storage::costs::NewAiCost {
            source: "thread_summary".into(),
            r#ref: Some(thread.to_string()),
            model: Some(cfg.model.clone()),
            units: serde_json::json!({
                "prompt_tokens": sum.prompt_tokens,
                "completion_tokens": sum.completion_tokens,
                "turns": turns.len(),
            }),
            usd,
            estimated: true,
            duration_secs: None,
            note: Some("resumo automático da thread".into()),
        };
        let _ = state.storage.add_ai_cost(&rec).await;
        tracing::info!(%thread, turns = done, chars = text.chars().count(), "resumo da thread atualizado");
        emit_thread_updated(&state, thread).await;
    });
}

/// Últimos turnos como transcrição "Usuário: … / Assistente: …" (sem notas de
/// anexo; cada lado cortado para não estourar a entrada do modelo).
fn thread_transcript(turns: &[will_storage::threads::TurnRecord]) -> String {
    const SIDE_MAX: usize = 2_000;
    let mut out = String::new();
    for t in turns {
        if t.is_error || t.error_kind.is_some() {
            continue;
        }
        let (prompt, _) = will_core::split_attachment_notes(&t.prompt);
        let prompt = if prompt.trim().is_empty() {
            t.prompt.trim()
        } else {
            prompt.trim()
        };
        if !prompt.is_empty() {
            out.push_str("Usuário: ");
            out.push_str(&will_core::tools::truncate(prompt, SIDE_MAX));
            out.push('\n');
        }
        if let Some(r) = t
            .result_text
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            out.push_str("Assistente: ");
            out.push_str(&will_core::tools::truncate(r, SIDE_MAX));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Uma linha só, sem marcação óbvia, cortada em palavra inteira com "…".
fn clip_summary(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let one_line = joined
        .trim()
        .trim_start_matches("Resumo:")
        .trim()
        .trim_matches(['"', '“', '”'])
        .trim()
        .to_string();
    let max = max_chars.max(40);
    if one_line.chars().count() <= max {
        return one_line;
    }
    let cut: String = one_line.chars().take(max - 1).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > max / 2 => cut[..i].to_string(),
        _ => cut,
    };
    format!("{}…", cut.trim_end_matches([',', ';', ':']))
}

/// Converte EngineEvent → persistência + Event.
pub fn spawn_engine_loop(state: Arc<AppState>) {
    let mut rx = state.engine.subscribe();
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(e) => e,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        skipped = n,
                        "eventos do motor perdidos (consumidor atrasado)"
                    );
                    continue;
                }
                Err(_) => break,
            };
            handle_engine_event(&state, ev).await;
        }
        tracing::info!("laço de eventos do motor encerrado");
    });
}

async fn emit_thread_updated(state: &AppState, thread: ThreadId) {
    if let Ok(t) = state.storage.get_thread(thread).await {
        let t = state.host().enrich(t);
        state.bus.emit(Event::ThreadUpdated { thread: t });
    }
}

async fn handle_engine_event(state: &Arc<AppState>, ev: EngineEvent) {
    let storage = &state.storage;
    match ev {
        EngineEvent::Session {
            thread,
            session_id,
            resumed,
            prompt_hash,
        } => {
            if let Err(e) = storage.set_thread_session(thread, Some(&session_id)).await {
                tracing::warn!(thread_id = %thread, error = %e, "sessão do claude não gravada");
            } else {
                tracing::debug!(thread_id = %thread, %session_id, resumed, "sessão do claude gravada");
            }
            // Sessão nova: guarda com que prompt de sistema ela nasceu.
            if let Some(hash) = prompt_hash {
                if let Err(e) = storage
                    .set_thread_session_prompt_hash(thread, Some(&hash))
                    .await
                {
                    tracing::warn!(thread_id = %thread, error = %e, "impressão digital do prompt não gravada");
                }
            }
            emit_thread_updated(state, thread).await;
        }
        EngineEvent::Sent {
            thread,
            turn_id,
            mid_turn,
        } => {
            state.bus.emit(Event::MessageAccepted {
                thread_id: thread,
                message_id: will_core::MessageId(turn_id.0),
                mid_turn,
            });
            emit_thread_updated(state, thread).await;
        }
        EngineEvent::Accepted { .. } => {}
        EngineEvent::TurnStarted { thread, turn_id } => {
            let _ = storage
                .set_thread_status(thread, ThreadStatus::Running)
                .await;
            state.bus.emit(Event::TurnStarted {
                thread_id: thread,
                turn_id,
            });
        }
        EngineEvent::Delta {
            thread,
            turn_id,
            delta,
        } => {
            if let Some(tid) = turn_id {
                let kind = match &delta {
                    EngineDelta::Narration { .. } => Some("narration"),
                    EngineDelta::ToolUse { .. } => Some("tool_use"),
                    EngineDelta::ToolResult { .. } => Some("tool_result"),
                    EngineDelta::Status { .. } => Some("status"),
                    EngineDelta::Thinking { .. } => Some("thinking"),
                    EngineDelta::TextDelta { .. } => None,
                };
                if let Some(k) = kind {
                    let _ = storage
                        .add_turn_event(tid, k, &serde_json::to_value(&delta).unwrap_or_default())
                        .await;
                }
            }
            state.bus.emit(Event::TurnDelta {
                thread_id: thread,
                turn_id,
                delta,
            });
        }
        EngineEvent::TurnFinished {
            thread,
            turn_id,
            merged,
            result,
        } => {
            let span = tracing::info_span!("turn", thread_id = %thread, turn_id = %turn_id);
            async {
            if let Err(e) = storage
                .finish_turn(
                    turn_id,
                    &result,
                    if result.interrupted { Some("interrupted") } else { None },
                )
                .await {
                tracing::error!(error = %e, "turno concluído mas não gravado no banco");
            }
            for m in &merged {
                // Turno mesclado: o texto guarda só o id do turno que o
                // absorveu (a UI agrupa os balões; `error_kind = "merged"`).
                let merged_res = TurnResult {
                    text: turn_id.to_string(),
                    is_error: false,
                    cost_usd: None,
                    duration_ms: None,
                    model: None,
                    session_id: None,
                    usage: None,
                    interrupted: false,
                };
                if let Err(e) = storage.finish_turn(*m, &merged_res, Some("merged")).await {
                    tracing::warn!(merged_turn_id = %m, error = %e, "turno mesclado não gravado");
                }
            }
            if let Some(c) = result.cost_usd {
                if let Err(e) = storage.add_thread_cost(thread, c).await {
                    tracing::warn!(error = %e, "custo da thread não acumulado");
                }
                let rec = will_storage::costs::NewAiCost {
                    source: "claude".into(),
                    r#ref: Some(format!("{thread}/{turn_id}")),
                    model: result.model.clone(),
                    units: result.usage.clone().unwrap_or(serde_json::Value::Null),
                    usd: c,
                    estimated: false,
                    duration_secs: result.duration_ms.map(|d| (d / 1000) as i64),
                    note: None,
                };
                if let Err(e) = storage.add_ai_cost(&rec).await {
                    tracing::warn!(error = %e, "custo do turno não registrado em ai_costs");
                }
                tracing::debug!(
                    cost_usd = c,
                    model = result.model.as_deref().unwrap_or(""),
                    duration_ms = result.duration_ms.unwrap_or(0),
                    is_error = result.is_error,
                    merged = merged.len(),
                    "custo do turno registrado"
                );
                state.bus.emit(Event::CostRecorded {
                    source: "claude".into(),
                    usd: c,
                    estimated: false,
                    summary: format!("Turno do Claude: US$ {c:.4}"),
                });
            } else {
                tracing::debug!(is_error = result.is_error, merged = merged.len(), "turno concluído sem custo informado");
            }
            if let Some(sid) = &result.session_id {
                if let Err(e) = storage.set_thread_session(thread, Some(sid)).await {
                    tracing::warn!(error = %e, "sessão do result não gravada");
                }
            }
            if let Err(e) = storage.set_thread_status(thread, ThreadStatus::Live).await {
                tracing::debug!(error = %e, "status da thread não atualizado");
            }
            state.bus.emit(Event::TurnFinished {
                thread_id: thread,
                turn_id,
                result,
            });
            emit_thread_updated(state, thread).await;
            maybe_summarize_thread(state.clone(), thread);
            }
            .instrument(span)
            .await;
        }
        EngineEvent::Cancelled { thread, turn_ids } => {
            let res = TurnResult {
                text: String::new(),
                is_error: true,
                cost_usd: None,
                duration_ms: None,
                model: None,
                session_id: None,
                usage: None,
                interrupted: true,
            };
            for tid in &turn_ids {
                let _ = storage.finish_turn(*tid, &res, Some("interrupted")).await;
                state.bus.emit(Event::TurnFailed {
                    thread_id: thread,
                    turn_id: Some(*tid),
                    error: "interrompido pelo usuário".into(),
                    kind: "interrupted".into(),
                });
            }
            let _ = storage.set_thread_status(thread, ThreadStatus::Idle).await;
            emit_thread_updated(state, thread).await;
        }
        EngineEvent::Dropped {
            thread,
            turn_id,
            reason,
        } => {
            let span = tracing::info_span!("turn", thread_id = %thread, turn_id = %turn_id);
            async {
            tracing::warn!(%reason, "turno falhou (dropped): o usuário precisa reenviar");
            let res = TurnResult {
                text: reason.clone(),
                is_error: true,
                cost_usd: None,
                duration_ms: None,
                model: None,
                session_id: None,
                usage: None,
                    interrupted: false,
            };
            if let Err(e) = storage.finish_turn(turn_id, &res, Some("dropped")).await {
                tracing::error!(error = %e, "turno descartado não gravado no banco");
            }
            let _ = storage.set_thread_status(thread, ThreadStatus::Idle).await;
            state.bus.emit(Event::TurnFailed { thread_id: thread, turn_id: Some(turn_id), error: format!("A instância do Claude reiniciou no meio do processamento ({reason}). Manda de novo."), kind: "dropped".into() });
            emit_thread_updated(state, thread).await;
            }
            .instrument(span)
            .await;
        }
        EngineEvent::StaleSession { thread } => {
            tracing::warn!(thread_id = %thread, "sessão do claude expirada: thread recomeça do zero");
            if let Err(e) = storage.set_thread_session(thread, None).await {
                tracing::warn!(thread_id = %thread, error = %e, "sessão expirada não limpa no banco");
            }
            state.bus.emit(Event::StaleSession { thread_id: thread });
        }
        EngineEvent::ProcessStarted { thread, pid } => {
            // Processo subiu: motor está pronto (limpa Degraded transitório de
            // auth/rate limit). A contagem de vivos vem de `engine.stats()`.
            tracing::debug!(thread_id = %thread, pid = ?pid, "processo do claude no ar");
            crate::modules::recompute_engine_status(state);
            emit_thread_updated(state, thread).await;
        }
        EngineEvent::ProcessExited {
            thread,
            code,
            stderr_tail,
        } => {
            if code.is_some_and(|c| c != 0) && !stderr_tail.trim().is_empty() {
                // `target: will_engine` mantém o módulo "engine" na aba Logs (via BusLayer).
                tracing::warn!(
                    target: "will_engine",
                    thread_id = %thread,
                    exit_code = ?code,
                    "claude saiu com código {code:?}: {}",
                    will_core::tools::truncate(&crate::logging::redact(&stderr_tail), 300)
                );
            }
            let _ = storage.set_thread_status(thread, ThreadStatus::Idle).await;
            emit_thread_updated(state, thread).await;
        }
        EngineEvent::AuthFailed { thread, detail } => {
            tracing::error!(thread_id = %thread, "motor degradado: autenticação do token falhou");
            state.set_module_status(will_core::Module::Engine, will_core::ModuleStatus::Degraded(format!("Autenticação falhou: {}. Gere um novo token com `claude setup-token` ou ative outro.", crate::logging::redact(&detail))));
        }
        EngineEvent::RateLimited { thread, detail } => {
            tracing::warn!(thread_id = %thread, "motor degradado: rate limit");
            state.set_module_status(
                will_core::Module::Engine,
                will_core::ModuleStatus::Degraded(format!(
                    "Rate limit: {}. Considere trocar o token ativo.",
                    crate::logging::redact(&detail)
                )),
            );
        }
        EngineEvent::PermissionDenied { thread, tool } => {
            tracing::warn!(target: "will_engine", thread_id = %thread, %tool, "thread {thread}: ação bloqueada por permissão ({tool}). Ajuste a allowlist em Motor Claude.");
        }
        EngineEvent::Retired { thread, reason } => {
            tracing::debug!(thread_id = %thread, %reason, "thread recolhida (idle)");
            let _ = storage.set_thread_status(thread, ThreadStatus::Idle).await;
            emit_thread_updated(state, thread).await;
        }
    }
}

/// Persiste aprovações/logs e dispara notificações nativas.
pub fn spawn_bus_persistence(state: Arc<AppState>) {
    let mut rx = state.bus.subscribe();
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(e) => e,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            };
            match ev {
                Event::ApprovalRequested { approval } => {
                    let span = tracing::info_span!(
                        "approval",
                        approval_id = %approval.id,
                        tool = %approval.tool,
                        thread_id = approval.thread_id.map(|t| t.to_string()).unwrap_or_default(),
                        decision = "pending"
                    );
                    async {
                        tracing::info!(
                            timeout_secs = approval.timeout_secs,
                            "aprovação pedida ao usuário"
                        );
                        if let Err(e) = state.storage.record_approval_request(&approval).await {
                            tracing::warn!(error = %e, "pedido de aprovação não gravado");
                        }
                        if state.settings.read().general.notifications
                            && will_platform::has_desktop()
                        {
                            will_platform::notify(
                                "will-ia: aprovação necessária",
                                &approval.summary,
                            );
                        }
                    }
                    .instrument(span)
                    .await;
                }
                Event::ApprovalDecided {
                    approval_id,
                    decision,
                } => {
                    // decisão por timeout não passa pelo decide(): registra aqui
                    if decision == ApprovalDecision::Timeout {
                        tracing::warn!(
                            approval_id = %approval_id,
                            decision = "expired",
                            "aprovação expirou sem resposta (negada)"
                        );
                        if let Err(e) = state
                            .storage
                            .record_approval_decision(approval_id, decision, "timeout")
                            .await
                        {
                            tracing::warn!(approval_id = %approval_id, error = %e, "expiração da aprovação não gravada");
                        }
                    }
                }
                Event::Notification { title, body } => {
                    // No servidor só faz sentido com desktop; os apps conectados
                    // recebem o evento pelo WS e notificam na máquina deles.
                    if state.settings.read().general.notifications && will_platform::has_desktop() {
                        will_platform::notify(&title, &body);
                    }
                }
                Event::Log {
                    level,
                    module,
                    message,
                    ..
                } => {
                    if level != "debug" && level != "trace" {
                        let _ = state.storage.log_event(&level, &module, &message).await;
                    }
                }
                Event::ModuleStatus { module, status } => {
                    if let Err(e) = state
                        .storage
                        .log_event("info", module.as_str(), &format!("status: {status:?}"))
                        .await
                    {
                        tracing::debug!(module = module.as_str(), error = %e, "status do módulo não gravado");
                    }
                }
                _ => {}
            }
        }
    });
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn clip_keeps_short_and_cuts_on_word() {
        assert_eq!(
            clip_summary("  Resumo:  \"Deploy do card 3266 feito\" ", 280),
            "Deploy do card 3266 feito"
        );
        let long = "palavra ".repeat(80);
        let c = clip_summary(&long, 60);
        assert!(c.ends_with('…'));
        assert!(c.chars().count() <= 60);
        assert!(!c.contains("  "));
    }

    #[test]
    fn transcript_skips_errors_and_attachment_notes() {
        let mk = |p: &str, r: Option<&str>, err: bool| will_storage::threads::TurnRecord {
            id: will_core::TurnId::default(),
            thread_id: ThreadId::default(),
            started_at: chrono::Utc::now(),
            finished_at: Some(chrono::Utc::now()),
            prompt: p.into(),
            result_text: r.map(str::to_string),
            is_error: err,
            error_kind: None,
            cost_usd: None,
            duration_ms: None,
            model: None,
            attachments: vec![],
            author: None,
        };
        let turns = vec![
            mk("Oi, sobe o deploy", Some("Subindo."), false),
            mk("falhou", Some("erro"), true),
        ];
        let t = thread_transcript(&turns);
        assert!(t.contains("Usuário: Oi, sobe o deploy"));
        assert!(t.contains("Assistente: Subindo."));
        assert!(!t.contains("falhou"));
    }
}
