//! Contratos pelos quais canais e módulos falam com o orquestrador (implementado em will-server).

use crate::ids::{ApprovalId, ThreadId, TurnId};
use crate::thread::{Attachment, Origin, ThreadSummary};
use crate::{ApprovalDecision, Event};
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Debug, Clone, serde::Serialize)]
pub struct ClaudeTokenInfo {
    pub id: String,
    pub label: String,
    pub active: bool,
    pub status: Option<String>,
    pub masked: String,
}

/// O que um canal (Telegram, UI, voz) pode pedir ao orquestrador.
#[async_trait::async_trait]
pub trait ThreadHost: Send + Sync {
    /// Devolve a thread ativa para a origem, criando se não existir.
    async fn ensure_thread(
        &self,
        origin: &Origin,
        title: Option<&str>,
    ) -> Result<ThreadSummary, String>;
    async fn get_thread(&self, thread: ThreadId) -> Result<ThreadSummary, String>;
    async fn list_threads(&self) -> Result<Vec<ThreadSummary>, String>;
    /// Escreve a mensagem no stdin do processo da thread imediatamente (inclusive mid-turn).
    async fn send_message(&self, thread: ThreadId, text: &str) -> Result<TurnId, String> {
        self.send_message_with(thread, text, &[]).await
    }
    /// Igual a [`send_message`](Self::send_message), registrando os anexos que
    /// acompanham a mensagem (o `text` já deve conter a nota para o cérebro).
    async fn send_message_with(
        &self,
        thread: ThreadId,
        text: &str,
        attachments: &[Attachment],
    ) -> Result<TurnId, String>;
    /// Igual a [`send_message_with`](Self::send_message_with), registrando o
    /// autor (`username` do app, `telegram:<user>`, `scheduler`…).
    async fn send_message_from(
        &self,
        thread: ThreadId,
        text: &str,
        attachments: &[Attachment],
        _author: Option<&str>,
    ) -> Result<TurnId, String> {
        self.send_message_with(thread, text, attachments).await
    }
    /// Mata o processo mantendo a sessão (volta com --resume).
    async fn restart_thread(&self, thread: ThreadId) -> Result<(), String>;
    /// Mata o processo e esquece a sessão (começa do zero).
    async fn reset_thread(&self, thread: ThreadId) -> Result<(), String>;
    async fn interrupt_thread(&self, thread: ThreadId) -> Result<(), String>;
    async fn delete_thread(&self, thread: ThreadId, purge_transcript: bool) -> Result<(), String>;
    /// Recria uma thread apagada a partir da origem e da sessão do Claude
    /// gravadas (usado pelo scheduler: o processo volta com `--resume` e, se a
    /// sessão também expirou, recomeça do zero sem perder a mensagem).
    /// Diferente de [`ensure_thread`](Self::ensure_thread), sempre cria.
    async fn revive_thread(
        &self,
        _origin: &Origin,
        _title: Option<&str>,
        _claude_session_id: Option<&str>,
    ) -> Result<ThreadSummary, String> {
        Err("não suportado".into())
    }
    /// Grava um questionário do agente na thread (aparece como bloco na
    /// conversa) e devolve o id. Não bloqueia: a resposta do usuário volta
    /// como mensagem normal da thread.
    async fn create_questionnaire(
        &self,
        _thread: ThreadId,
        _spec: &crate::questionnaire::QuestionnaireSpec,
    ) -> Result<String, String> {
        Err("não suportado".into())
    }
    fn subscribe(&self) -> broadcast::Receiver<Event>;
    fn claude_tokens(&self) -> Vec<ClaudeTokenInfo>;
    /// Testa e ativa o token; retorna quantas threads vivas foram derrubadas.
    async fn switch_claude_token(&self, id: &str) -> Result<usize, String>;
    fn decide_approval(&self, id: ApprovalId, decision: ApprovalDecision, via: &str) -> bool;
    fn uptime_secs(&self) -> u64;
}

pub type SharedThreadHost = Arc<dyn ThreadHost>;

/// O que a voz (Realtime) precisa do orquestrador: **só leitura** das threads, em 3 passos
/// (achar a thread → achar mensagens nela → ver o contexto em volta de uma mensagem).
/// A voz não envia nada ao cérebro; quem escreve nas threads é o usuário, pelo chat.
#[async_trait::async_trait]
pub trait BrainHost: Send + Sync {
    /// 1) Busca inteligente de threads (título + resumo), mais relevantes primeiro.
    /// Query vazia = as mais recentes. Cada item traz a dica do próximo passo.
    async fn search_threads(&self, query: &str, limit: usize) -> Result<serde_json::Value, String>;
    /// 2) Busca inteligente nas mensagens de uma thread (id/prefixo ou título).
    async fn search_messages(
        &self,
        thread: &str,
        query: &str,
        limit: usize,
    ) -> Result<serde_json::Value, String>;
    /// Últimas `count` mensagens de uma thread (da mais recente para a mais antiga), com o texto
    /// (cortado em `max_chars`), para a voz ler o que foi respondido.
    async fn last_messages(
        &self,
        thread: &str,
        count: usize,
        max_chars: usize,
    ) -> Result<serde_json::Value, String>;
    /// Envia `message` à thread (id/prefixo ou título) como pedido do usuário e **volta na hora**:
    /// não espera a resposta do agente (o usuário pede a leitura depois).
    async fn send_to_thread(
        &self,
        thread: &str,
        message: &str,
    ) -> Result<serde_json::Value, String>;
    /// 3) Contexto local: `before` mensagens antes e `after` depois de `message_id`.
    async fn message_context(
        &self,
        thread: &str,
        message_id: &str,
        before: usize,
        after: usize,
        max_chars: usize,
    ) -> Result<serde_json::Value, String>;
    fn subscribe(&self) -> broadcast::Receiver<Event>;
}
