//! will-client — cliente tipado da API local do will-ia (`docs/22`) para o app
//! desktop e para automações. HTTP/1.1-2 via `reqwest`, eventos pelo WS
//! `/api/events` (com reconexão) e áudio da voz pelo WS `/api/voice/audio`.
//!
//! O app nunca fala com o `AppState` diretamente: tudo passa por aqui, em
//! loopback ou remoto (`docs/26`, ADR-0019).

#[cfg(not(target_arch = "wasm32"))]
pub mod voice;
#[cfg(target_arch = "wasm32")]
#[path = "voice_web.rs"]
pub mod voice;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::{sleep, EventsHandle};

#[cfg(not(target_arch = "wasm32"))]
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use will_core::Event;

pub use voice::{AudioOut, VoiceLink};

/// Eventos da leitura em voz em streaming ([`Api::voice_read`]).
#[derive(Debug, Clone)]
pub enum VoiceRead {
    /// Taxa de amostragem do PCM que vem a seguir (Hz).
    Rate(u32),
    /// Pedaço de PCM16 LE mono.
    Pcm(bytes::Bytes),
}

/// Como validar o certificado do servidor (só para `https://`).
#[derive(Debug, Clone, Default)]
pub struct TlsOptions {
    /// Certificado/CA do servidor em PEM (o autoassinado gerado por ele), fixado no perfil.
    pub ca_pem: Option<String>,
    /// Aceitar qualquer certificado (não recomendado; só para testes).
    pub insecure: bool,
}

#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    token: String,
    http: reqwest::Client,
    /// Config rustls para o WebSocket (mesma política do HTTP).
    #[cfg(not(target_arch = "wasm32"))]
    ws_tls: Option<Arc<rustls::ClientConfig>>,
}

/// Verificador que aceita qualquer certificado (modo inseguro explícito).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
struct NoVerify(rustls::crypto::CryptoProvider);

#[cfg(not(target_arch = "wasm32"))]
impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ws_tls_config(tls: &TlsOptions) -> Option<Arc<rustls::ClientConfig>> {
    let provider = rustls::crypto::ring::default_provider();
    if tls.insecure {
        let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider.clone()))
            .with_safe_default_protocol_versions()
            .ok()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider)))
            .with_no_client_auth();
        return Some(Arc::new(cfg));
    }
    let pem = tls.ca_pem.as_deref()?.trim();
    if pem.is_empty() {
        return None;
    }
    let mut roots = rustls::RootCertStore::empty();
    let mut reader = std::io::Cursor::new(pem.as_bytes());
    for cert in rustls_pemfile::certs(&mut reader).flatten() {
        let _ = roots.add(cert);
    }
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Arc::new(cfg))
}

/// SHA-256 (hex) do primeiro certificado de um PEM, para conferir com `/api/health`.
#[cfg(not(target_arch = "wasm32"))]
pub fn pem_fingerprint(pem: &str) -> Option<String> {
    use sha2::Digest;
    let mut reader = std::io::Cursor::new(pem.as_bytes());
    let cert = rustls_pemfile::certs(&mut reader).next()?.ok()?;
    let mut h = sha2::Sha256::new();
    h.update(cert.as_ref());
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// No navegador quem valida o certificado é o próprio navegador.
#[cfg(target_arch = "wasm32")]
pub fn pem_fingerprint(_pem: &str) -> Option<String> {
    None
}

/// Resultado padrão: corpo JSON ou mensagem de erro legível (campo `error`
/// da API, ou erro de transporte).
pub type ApiResult = Result<Value, String>;

/// O que o laço de eventos entrega ao app.
#[derive(Debug, Clone)]
// `Event` cresceu com os eventos das triggers (mensagem do WhatsApp); o canal
// é de baixo volume, não vale o Box.
#[allow(clippy::large_enum_variant)]
pub enum ClientEvent {
    Connected,
    Disconnected(String),
    Event(Event),
}

impl Client {
    /// `base` = `http://127.0.0.1:47300` (sem barra final). `token` = token de sessão.
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self::with_tls(base, token, &TlsOptions::default())
    }

    /// No navegador o TLS é do próprio navegador: `tls` é ignorado.
    #[cfg(target_arch = "wasm32")]
    pub fn with_tls(base: impl Into<String>, token: impl Into<String>, _tls: &TlsOptions) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: token.into(),
            http: reqwest::Client::new(),
        }
    }

    /// Como [`new`](Self::new), com política de certificado para `https://`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_tls(base: impl Into<String>, token: impl Into<String>, tls: &TlsOptions) -> Self {
        let mut b = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(5));
        if tls.insecure {
            b = b.danger_accept_invalid_certs(true);
        } else if let Some(pem) = tls
            .ca_pem
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            if let Ok(certs) = reqwest::Certificate::from_pem_bundle(pem.as_bytes()) {
                for c in certs {
                    b = b.add_root_certificate(c);
                }
            }
        }
        let http = b.build().unwrap_or_default();
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: token.into(),
            http,
            ws_tls: ws_tls_config(tls),
        }
    }

    /// Abre um WebSocket na API respeitando a política TLS do cliente.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn connect_ws(
        &self,
        url: &str,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Error,
    > {
        let connector = self
            .ws_tls
            .clone()
            .map(tokio_tungstenite::Connector::Rustls);
        let (ws, _) =
            tokio_tungstenite::connect_async_tls_with_config(url, None, false, connector).await?;
        Ok(ws)
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    /// `ws://…` ou `wss://…` equivalente à base.
    pub fn ws_base(&self) -> String {
        if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{}", self.base)
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Verdadeiro quando o servidor é esta máquina (loopback): a UI pode
    /// oferecer "abrir pasta" e outras ações locais.
    #[cfg(target_arch = "wasm32")]
    pub fn is_local(&self) -> bool {
        // Mesmo servido por `localhost`, a página não alcança o disco da máquina.
        false
    }

    /// Verdadeiro quando o servidor é esta máquina (loopback).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_local(&self) -> bool {
        let host = self
            .base
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        host.starts_with("127.0.0.1") || host.starts_with("localhost") || host.starts_with("[::1]")
    }

    fn url(&self, path: &str) -> String {
        let p = path.trim_start_matches('/');
        if p.starts_with("api/") {
            format!("{}/{p}", self.base)
        } else {
            format!("{}/api/{p}", self.base)
        }
    }

    async fn finish(resp: Result<reqwest::Response, reqwest::Error>) -> ApiResult {
        let resp = resp.map_err(|e| transport_error(&e))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)));
        }
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| {
                if text.trim().is_empty() {
                    format!("HTTP {status}")
                } else {
                    will_core::tools::truncate(text.trim(), 300)
                }
            });
        Err(msg)
    }

    // ----- genéricos (qualquer rota de docs/22) -----

    pub async fn get(&self, path: &str) -> ApiResult {
        Self::finish(
            self.http
                .get(self.url(path))
                .bearer_auth(&self.token)
                .send()
                .await,
        )
        .await
    }

    /// GET com query string (`&[("limit", "300")]`); valores vazios são omitidos.
    pub async fn get_q(&self, path: &str, query: &[(&str, String)]) -> ApiResult {
        let url = format!("{}{}", self.url(path), query_string(query));
        Self::finish(self.http.get(url).bearer_auth(&self.token).send().await).await
    }

    pub async fn post(&self, path: &str, body: Option<Value>) -> ApiResult {
        let mut r = self.http.post(self.url(path)).bearer_auth(&self.token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        Self::finish(r.send().await).await
    }

    pub async fn put(&self, path: &str, body: Value) -> ApiResult {
        Self::finish(
            self.http
                .put(self.url(path))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await,
        )
        .await
    }

    pub async fn patch(&self, path: &str, body: Value) -> ApiResult {
        Self::finish(
            self.http
                .patch(self.url(path))
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await,
        )
        .await
    }

    pub async fn delete(&self, path: &str) -> ApiResult {
        Self::finish(
            self.http
                .delete(self.url(path))
                .bearer_auth(&self.token)
                .send()
                .await,
        )
        .await
    }

    pub async fn delete_q(&self, path: &str, query: &[(&str, String)]) -> ApiResult {
        let url = format!("{}{}", self.url(path), query_string(query));
        Self::finish(self.http.delete(url).bearer_auth(&self.token).send().await).await
    }

    // ----- autenticação e usuários -----

    /// `POST /api/auth/login` sem token (função associada: ainda não há sessão).
    pub async fn login(
        base: &str,
        login: &str,
        password: &str,
        client: Option<&str>,
    ) -> Result<Value, String> {
        let c = Client::new(base, "");
        let url = c.url("auth/login");
        let body = json!({ "login": login, "password": password, "client": client });
        Self::finish(c.http.post(url).json(&body).send().await).await
    }
    pub async fn logout(&self) -> ApiResult {
        self.post("auth/logout", None).await
    }
    pub async fn me(&self) -> ApiResult {
        self.get("auth/me").await
    }
    pub async fn change_password(&self, current: &str, new: &str) -> ApiResult {
        self.post(
            "auth/password",
            Some(json!({ "current": current, "new": new })),
        )
        .await
    }
    pub async fn users(&self) -> ApiResult {
        self.get("users").await
    }
    pub async fn create_user(&self, body: Value) -> ApiResult {
        self.post("users", Some(body)).await
    }
    pub async fn patch_user(&self, id: &str, body: Value) -> ApiResult {
        self.patch(&format!("users/{id}"), body).await
    }
    pub async fn deactivate_user(&self, id: &str) -> ApiResult {
        self.delete(&format!("users/{id}")).await
    }
    pub async fn user_sessions(&self, id: &str) -> ApiResult {
        self.get(&format!("users/{id}/sessions")).await
    }

    // ----- sistema -----

    pub async fn health(&self) -> ApiResult {
        self.get("health").await
    }
    pub async fn status(&self) -> ApiResult {
        self.get("status").await
    }
    pub async fn settings(&self) -> ApiResult {
        self.get("settings").await
    }
    /// `PUT /api/settings { section, value }`.
    pub async fn put_settings(&self, section: &str, value: Value) -> ApiResult {
        self.put("settings", json!({ "section": section, "value": value }))
            .await
    }
    pub async fn set_secret(&self, key: &str, value: &str) -> ApiResult {
        self.post("secrets", Some(json!({ "key": key, "value": value })))
            .await
    }
    pub async fn delete_secret(&self, key: &str) -> ApiResult {
        self.delete(&format!("secrets/{key}")).await
    }
    pub async fn logs(&self, query: &[(&str, String)]) -> ApiResult {
        self.get_q("logs", query).await
    }
    pub async fn costs(&self, limit: Option<usize>, source: Option<&str>) -> ApiResult {
        self.get_q(
            "costs",
            &[
                ("limit", limit.map(|l| l.to_string()).unwrap_or_default()),
                ("source", source.unwrap_or_default().to_string()),
            ],
        )
        .await
    }
    pub async fn costs_summary(&self, source: Option<&str>) -> ApiResult {
        self.get_q(
            "costs/summary",
            &[("source", source.unwrap_or_default().to_string())],
        )
        .await
    }
    pub async fn diagnostics(&self) -> ApiResult {
        self.get("diagnostics").await
    }

    // ----- threads -----

    pub async fn threads(&self) -> ApiResult {
        self.get("threads").await
    }
    pub async fn create_thread(&self, title: Option<&str>) -> ApiResult {
        self.post("threads", title.map(|t| json!({ "title": t })))
            .await
    }
    pub async fn thread(&self, id: &str) -> ApiResult {
        self.get(&format!("threads/{id}")).await
    }
    pub async fn rename_thread(&self, id: &str, title: &str) -> ApiResult {
        self.patch(&format!("threads/{id}"), json!({ "title": title }))
            .await
    }
    pub async fn delete_thread(&self, id: &str, purge_transcript: bool) -> ApiResult {
        self.delete_q(
            &format!("threads/{id}"),
            &[(
                "purge",
                if purge_transcript {
                    "true".into()
                } else {
                    String::new()
                },
            )],
        )
        .await
    }
    pub async fn turns(&self, id: &str) -> ApiResult {
        self.get(&format!("threads/{id}/turns")).await
    }
    /// Caminhos de anexos são do **servidor** (em loopback, locais).
    /// Questionários do agente (`ask_user`) da thread.
    pub async fn questionnaires(&self, thread_id: &str) -> ApiResult {
        self.get(&format!("threads/{thread_id}/questionnaires"))
            .await
    }
    /// Responde um questionário: `answers` = `[{ selected: [índices], other }]`,
    /// uma por pergunta. O servidor envia o resumo à thread como mensagem do usuário.
    pub async fn answer_questionnaire(&self, id: &str, answers: Value) -> ApiResult {
        self.post(
            &format!("questionnaires/{id}/answer"),
            Some(json!({ "answers": answers })),
        )
        .await
    }
    pub async fn send_message(&self, id: &str, text: &str, attachments: Vec<String>) -> ApiResult {
        self.post(
            &format!("threads/{id}/messages"),
            Some(json!({ "text": text, "attachments": attachments })),
        )
        .await
    }
    pub async fn restart_thread(&self, id: &str) -> ApiResult {
        self.post(&format!("threads/{id}/restart"), None).await
    }
    pub async fn reset_thread(&self, id: &str) -> ApiResult {
        self.post(&format!("threads/{id}/reset"), None).await
    }
    /// Prompt próprio da thread (texto vazio remove).
    pub async fn set_thread_prompt(&self, id: &str, prompt: &str) -> ApiResult {
        self.put(&format!("threads/{id}/prompt"), json!({ "prompt": prompt }))
            .await
    }
    /// Marca a thread como lida (zera as não lidas).
    pub async fn mark_thread_read(&self, id: &str) -> ApiResult {
        self.post(&format!("threads/{id}/read"), None).await
    }
    /// Marca todas as threads como lidas.
    pub async fn mark_all_threads_read(&self) -> ApiResult {
        self.post("threads/read-all", None).await
    }
    pub async fn interrupt_thread(&self, id: &str) -> ApiResult {
        self.post(&format!("threads/{id}/interrupt"), None).await
    }
    pub async fn turn_events(&self, turn_id: &str) -> ApiResult {
        self.get(&format!("turns/{turn_id}/events")).await
    }

    // ----- motor -----

    pub async fn engine_tokens(&self) -> ApiResult {
        self.get("engine/tokens").await
    }
    /// `activate`: testa e ativa logo após cadastrar.
    pub async fn add_engine_token(&self, label: &str, token: &str, activate: bool) -> ApiResult {
        self.post(
            "engine/tokens",
            Some(json!({ "label": label, "token": token, "activate": activate })),
        )
        .await
    }
    pub async fn test_engine_token(&self, id: &str) -> ApiResult {
        self.post(&format!("engine/tokens/{id}/test"), None).await
    }
    pub async fn activate_engine_token(&self, id: &str) -> ApiResult {
        self.post(&format!("engine/tokens/{id}/activate"), None)
            .await
    }
    pub async fn delete_engine_token(&self, id: &str) -> ApiResult {
        self.delete(&format!("engine/tokens/{id}")).await
    }
    pub async fn engine_check(&self) -> ApiResult {
        self.get("engine/check").await
    }

    // ----- base de conhecimento -----

    pub async fn kb_status(&self) -> ApiResult {
        self.get("kb/status").await
    }
    pub async fn kb_scaffold(&self) -> ApiResult {
        self.post("kb/scaffold", None).await
    }
    pub async fn kb_open(&self) -> ApiResult {
        self.post("kb/open", None).await
    }
    /// Reinicia o servidor (admin): ele sai e o serviço do sistema o religa.
    /// 409 quando não há quem religue.
    pub async fn server_restart(&self) -> ApiResult {
        self.post("system/restart", None).await
    }
    pub async fn kb_mcp_json(&self) -> ApiResult {
        self.get("kb/mcp-json").await
    }
    /// Subpastas de um diretório do servidor (`None` = home). Para escolher a KB remotamente.
    pub async fn kb_browse(&self, path: Option<&str>) -> ApiResult {
        self.get_q(
            "kb/browse",
            &[("path", path.unwrap_or_default().to_string())],
        )
        .await
    }

    // ----- arquivos -----

    /// Envia bytes para `<kb>/inbox/ui/` e devolve o anexo (`{name, mime, path, size}`).
    pub async fn upload(&self, name: &str, bytes: Vec<u8>) -> ApiResult {
        let url = format!(
            "{}{}",
            self.url("uploads"),
            query_string(&[("name", name.to_string())])
        );
        Self::finish(
            self.http
                .post(url)
                .bearer_auth(&self.token)
                .header("content-type", "application/octet-stream")
                .body(bytes)
                .send()
                .await,
        )
        .await
    }

    /// Conteúdo de um arquivo da KB do servidor (miniaturas, abrir/baixar).
    pub async fn file_bytes(&self, path: &str) -> Result<(String, Vec<u8>), String> {
        let url = format!(
            "{}{}",
            self.url("files"),
            query_string(&[("path", path.to_string())])
        );
        let resp = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| transport_error(&e))?;
        let status = resp.status();
        let mime = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes).to_string();
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        Ok((mime, bytes.to_vec()))
    }

    // ----- MCP / aprovações -----

    pub async fn mcp_script_token(&self) -> ApiResult {
        self.get("mcp/script-token").await
    }
    pub async fn mcp_rotate_script_token(&self) -> ApiResult {
        self.post("mcp/script-token/rotate", None).await
    }
    pub async fn mcp_tools(&self) -> ApiResult {
        self.get("mcp/tools").await
    }
    pub async fn mcp_set_policy(&self, tool: &str, policy: &str) -> ApiResult {
        self.put(
            &format!("mcp/tools/{tool}/policy"),
            json!({ "policy": policy }),
        )
        .await
    }
    /// Destinatários confiáveis por canal (política `auto_listed`).
    pub async fn mcp_trusted(&self) -> ApiResult {
        self.get("mcp/trusted").await
    }
    /// `channel`: `whatsapp` | `email`; `value` como digitado (o servidor normaliza).
    pub async fn mcp_trusted_add(&self, channel: &str, value: &str, label: &str) -> ApiResult {
        self.post(
            "mcp/trusted",
            Some(json!({ "channel": channel, "value": value, "label": label })),
        )
        .await
    }
    pub async fn mcp_trusted_remove(&self, channel: &str, key: &str) -> ApiResult {
        self.post(
            "mcp/trusted/remove",
            Some(json!({ "channel": channel, "value": key })),
        )
        .await
    }
    pub async fn mcp_calls(&self, query: &[(&str, String)]) -> ApiResult {
        self.get_q("mcp/calls", query).await
    }
    pub async fn approvals(&self) -> ApiResult {
        self.get("approvals").await
    }
    pub async fn approvals_history(&self, query: &[(&str, String)]) -> ApiResult {
        self.get_q("approvals/history", query).await
    }
    pub async fn decide_approval(&self, id: &str, body: Value) -> ApiResult {
        self.post(&format!("approvals/{id}"), Some(body)).await
    }
    pub async fn external_mcps(&self) -> ApiResult {
        self.get("mcp/external").await
    }
    pub async fn external_import_claude(&self) -> ApiResult {
        self.post("mcp/external/import-claude", None).await
    }
    pub async fn external_import_json(&self, body: Value) -> ApiResult {
        self.post("mcp/external/import-json", Some(body)).await
    }
    pub async fn external_put(&self, name: &str, body: Value) -> ApiResult {
        self.put(&format!("mcp/external/{name}"), body).await
    }
    pub async fn external_delete(&self, name: &str) -> ApiResult {
        self.delete(&format!("mcp/external/{name}")).await
    }
    pub async fn external_test(&self, name: &str) -> ApiResult {
        self.post(&format!("mcp/external/{name}/test"), None).await
    }

    // ----- agendamentos -----

    pub async fn schedules(&self, thread_id: Option<&str>) -> ApiResult {
        self.get_q(
            "schedules",
            &[("thread_id", thread_id.unwrap_or_default().to_string())],
        )
        .await
    }
    pub async fn create_schedule(&self, body: Value) -> ApiResult {
        self.post("schedules", Some(body)).await
    }
    pub async fn schedule_preview(
        &self,
        cron: &str,
        timezone: Option<&str>,
        n: usize,
    ) -> ApiResult {
        self.get_q(
            "schedules/preview",
            &[
                ("cron", cron.to_string()),
                ("timezone", timezone.unwrap_or_default().to_string()),
                ("n", n.to_string()),
            ],
        )
        .await
    }
    pub async fn schedule(&self, id: &str) -> ApiResult {
        self.get(&format!("schedules/{id}")).await
    }
    pub async fn update_schedule(&self, id: &str, body: Value) -> ApiResult {
        self.put(&format!("schedules/{id}"), body).await
    }
    pub async fn delete_schedule(&self, id: &str) -> ApiResult {
        self.delete(&format!("schedules/{id}")).await
    }

    // ----- backup / restore (docs/10) -----

    pub async fn backup_info(&self) -> ApiResult {
        self.get("backup/info").await
    }
    /// Tamanho da base de conhecimento (inteira e sem o que o git ignora).
    pub async fn backup_kb_size(&self) -> ApiResult {
        self.get("backup/kb-size").await
    }
    /// Baixa o `.zip` do backup direto para `dest` (streaming; com a base de
    /// conhecimento ele passa de GBs). Devolve os bytes gravados.
    #[cfg(target_arch = "wasm32")]
    pub async fn backup_to_file(
        &self,
        _dest: std::path::PathBuf,
        _opts: BackupOptions,
    ) -> Result<u64, String> {
        Err(NO_DISK.into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn backup_to_file(
        &self,
        dest: std::path::PathBuf,
        opts: BackupOptions,
    ) -> Result<u64, String> {
        use tokio::io::AsyncWriteExt;
        let url = format!(
            "{}{}",
            self.url("backup"),
            query_string(&[
                ("browser", opts.browser.to_string()),
                ("whatsapp", opts.whatsapp.to_string()),
                ("kb", opts.kb.to_string()),
                ("kb_all", opts.kb_all.to_string()),
            ])
        );
        let mut resp = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .timeout(LONG_TRANSFER)
            .send()
            .await
            .map_err(|e| transport_error(&e))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        let mut part = dest.clone().into_os_string();
        part.push(".part");
        let part = std::path::PathBuf::from(part);
        let io = |p: &std::path::Path, e: std::io::Error| format!("{}: {e}", p.display());
        let mut out = tokio::fs::File::create(&part)
            .await
            .map_err(|e| io(&part, e))?;
        let mut total = 0u64;
        let r: Result<(), String> = async {
            while let Some(chunk) = resp.chunk().await.map_err(|e| transport_error(&e))? {
                total += chunk.len() as u64;
                out.write_all(&chunk).await.map_err(|e| io(&part, e))?;
            }
            out.flush().await.map_err(|e| io(&part, e))
        }
        .await;
        drop(out);
        if let Err(e) = r {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(e);
        }
        tokio::fs::rename(&part, &dest)
            .await
            .map_err(|e| io(&dest, e))?;
        Ok(total)
    }
    /// Chave do cofre da instância (`{ key }`); o backup não a leva.
    pub async fn backup_key(&self) -> ApiResult {
        self.get("backup/key").await
    }
    /// Sobe um `.zip` de backup (streaming do disco); o serviço valida, agenda e
    /// reinicia. `vault_key`: chave do cofre da máquina de origem (vazia = tenta a daqui).
    #[cfg(target_arch = "wasm32")]
    pub async fn restore_file(&self, _path: std::path::PathBuf, _vault_key: String) -> ApiResult {
        Err(NO_DISK.into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn restore_file(&self, path: std::path::PathBuf, vault_key: String) -> ApiResult {
        use tokio::io::AsyncReadExt;
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file
            .metadata()
            .await
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        let stream = futures::stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; 1024 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        Self::finish(
            self.http
                .post(self.url("restore"))
                .bearer_auth(&self.token)
                .header("content-type", "application/zip")
                .header("content-length", len)
                .header("x-vault-key", vault_key.trim())
                .timeout(LONG_TRANSFER)
                .body(reqwest::Body::wrap_stream(stream))
                .send()
                .await,
        )
        .await
    }

    // ----- gravações de conversa (docs/32) -----

    pub async fn recordings(&self) -> ApiResult {
        self.get("recordings").await
    }
    /// `{recording, other_label, segments, text}`.
    pub async fn recording(&self, id: &str) -> ApiResult {
        self.get(&format!("recordings/{id}")).await
    }
    /// Sobe o WAV estéreo gravado pelo app (streaming do disco). `query`:
    /// `started_at`, `with`, `subject`, `has_system`.
    #[cfg(target_arch = "wasm32")]
    pub async fn upload_recording(
        &self,
        _path: std::path::PathBuf,
        _query: Vec<(&'static str, String)>,
    ) -> ApiResult {
        Err(NO_DISK.into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn upload_recording(
        &self,
        path: std::path::PathBuf,
        query: Vec<(&'static str, String)>,
    ) -> ApiResult {
        use tokio::io::AsyncReadExt;
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file
            .metadata()
            .await
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        let stream = futures::stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; 1024 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        let url = format!("{}{}", self.url("recordings"), query_string(&query));
        Self::finish(
            self.http
                .post(url)
                .bearer_auth(&self.token)
                .header("content-type", "audio/wav")
                .header("content-length", len)
                .timeout(LONG_TRANSFER)
                .body(reqwest::Body::wrap_stream(stream))
                .send()
                .await,
        )
        .await
    }
    /// O WAV de uma gravação (para tocar no app).
    pub async fn recording_audio(&self, id: &str) -> Result<Vec<u8>, String> {
        let resp = self
            .http
            .get(self.url(&format!("recordings/{id}/audio")))
            .bearer_auth(&self.token)
            .timeout(LONG_TRANSFER)
            .send()
            .await
            .map_err(|e| transport_error(&e))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes).to_string();
            return Err(serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}")));
        }
        Ok(bytes.to_vec())
    }
    pub async fn set_recording_labels(
        &self,
        id: &str,
        with_whom: &str,
        subject: &str,
    ) -> ApiResult {
        self.patch(
            &format!("recordings/{id}"),
            json!({ "with_whom": with_whom, "subject": subject }),
        )
        .await
    }
    pub async fn transcribe_recording(&self, id: &str) -> ApiResult {
        self.post(&format!("recordings/{id}/transcribe"), None)
            .await
    }
    /// Abre uma thread com a transcrição; devolve `{thread_id}`.
    pub async fn ask_recording(&self, id: &str) -> ApiResult {
        self.post(&format!("recordings/{id}/ask"), None).await
    }
    pub async fn delete_recording(&self, id: &str) -> ApiResult {
        self.delete(&format!("recordings/{id}")).await
    }

    // ----- tarefas (docs/31) -----

    /// `filter`: pending | running | overdue | upcoming | done | all.
    pub async fn tasks(&self, filter: &str) -> ApiResult {
        self.get(&format!("tasks?filter={filter}")).await
    }
    pub async fn create_task(&self, body: Value) -> ApiResult {
        self.post("tasks", Some(body)).await
    }
    pub async fn update_task(&self, id: &str, body: Value) -> ApiResult {
        self.put(&format!("tasks/{id}"), body).await
    }
    pub async fn delete_task(&self, id: &str) -> ApiResult {
        self.delete(&format!("tasks/{id}")).await
    }
    pub async fn complete_task(&self, id: &str) -> ApiResult {
        self.post(&format!("tasks/{id}/complete"), None).await
    }
    /// Fecha como não realizada.
    pub async fn skip_task(&self, id: &str) -> ApiResult {
        self.post(&format!("tasks/{id}/skip"), None).await
    }
    pub async fn reopen_task(&self, id: &str) -> ApiResult {
        self.post(&format!("tasks/{id}/reopen"), None).await
    }
    /// Sincroniza tarefas ↔ Google Calendar: `{from, to}` (`YYYY-MM-DD`) e
    /// `calendar_id` opcionais; devolve o relatório.
    pub async fn sync_tasks_calendar(&self, body: Value) -> ApiResult {
        self.post("tasks/sync-calendar", Some(body)).await
    }
    // ----- triggers -----
    pub async fn triggers(&self) -> ApiResult {
        self.get("triggers").await
    }
    pub async fn create_trigger(&self, body: Value) -> ApiResult {
        self.post("triggers", Some(body)).await
    }
    pub async fn update_trigger(&self, id: &str, body: Value) -> ApiResult {
        self.put(&format!("triggers/{id}"), body).await
    }
    pub async fn delete_trigger(&self, id: &str) -> ApiResult {
        self.delete(&format!("triggers/{id}")).await
    }
    pub async fn trigger_runs(&self, id: &str) -> ApiResult {
        self.get(&format!("triggers/{id}/runs")).await
    }
    pub async fn test_trigger(&self, id: &str) -> ApiResult {
        self.post(&format!("triggers/{id}/test"), None).await
    }
    pub async fn triggers_gmail_poll(&self) -> ApiResult {
        self.post("triggers/gmail/poll", None).await
    }
    /// Contas e conversas do WhatsApp (seletor de contatos das triggers).
    pub async fn wa_chats(&self, q: &str) -> ApiResult {
        self.get_q(
            "whatsapp/chats",
            &[("q", q.to_string()), ("limit", "300".into())],
        )
        .await
    }
    pub async fn run_schedule(&self, id: &str) -> ApiResult {
        self.post(&format!("schedules/{id}/run"), None).await
    }

    // ----- Browser CDP -----

    pub async fn browser_status(&self) -> ApiResult {
        self.get("browser/status").await
    }
    pub async fn browser_detect(&self) -> ApiResult {
        self.get("browser/detect").await
    }
    pub async fn browser_traffic(&self, after: u64, limit: usize) -> ApiResult {
        self.get_q(
            "browser/traffic",
            &[("after", after.to_string()), ("limit", limit.to_string())],
        )
        .await
    }
    pub async fn browser_traffic_clear(&self) -> ApiResult {
        self.post("browser/traffic/clear", None).await
    }
    pub async fn browser_launch(&self) -> ApiResult {
        self.post("browser/launch", None).await
    }
    pub async fn browser_close(&self) -> ApiResult {
        self.post("browser/close", None).await
    }
    pub async fn browser_test_upstream(&self) -> ApiResult {
        self.post("browser/test/upstream", None).await
    }
    pub async fn browser_test_new_tab(&self, url: Option<&str>) -> ApiResult {
        self.post("browser/test/new-tab", url.map(|u| json!({ "url": u })))
            .await
    }
    pub async fn browser_test_agent_browser(&self) -> ApiResult {
        self.post("browser/test/agent-browser", None).await
    }
    pub async fn browser_install_status(&self) -> ApiResult {
        self.get("browser/install/status").await
    }
    pub async fn browser_install_job(&self) -> ApiResult {
        self.get("browser/install/job").await
    }
    pub async fn browser_install_agent_browser(&self) -> ApiResult {
        self.post("browser/install/agent-browser", None).await
    }
    pub async fn browser_install_chromium(&self) -> ApiResult {
        self.post("browser/install/chromium", None).await
    }
    pub async fn browser_install_skill(&self) -> ApiResult {
        self.post("browser/install/skill", None).await
    }

    // ----- integrações -----

    pub async fn telegram_test(&self) -> ApiResult {
        self.post("telegram/test", None).await
    }
    pub async fn telegram_status(&self) -> ApiResult {
        self.get("telegram/status").await
    }
    /// Cria um tópico no fórum para cada thread do app (espelho app ↔ Telegram).
    pub async fn telegram_sync_threads(&self) -> ApiResult {
        self.post("telegram/sync-threads", None).await
    }
    /// `GET /api/telemetry/status`: contadores, fila, último envio/erro e
    /// `instance_id` da telemetria (Axiom).
    pub async fn telemetry_status(&self) -> ApiResult {
        self.get("telemetry/status").await
    }
    /// `POST /api/telemetry/test`: manda um evento de teste com o token/dataset salvos.
    pub async fn telemetry_test(&self) -> ApiResult {
        self.post("telemetry/test", None).await
    }
    /// `GET /api/telemetry/client-config`: destino OTLP para o app enviar os próprios logs (admin).
    pub async fn telemetry_client_config(&self) -> ApiResult {
        self.get("telemetry/client-config").await
    }
    pub async fn voice_start(&self) -> ApiResult {
        self.post("voice/start", None).await
    }
    pub async fn voice_stop(&self) -> ApiResult {
        self.post("voice/stop", None).await
    }
    pub async fn voice_toggle(&self) -> ApiResult {
        self.post("voice/toggle", None).await
    }
    pub async fn voice_status(&self) -> ApiResult {
        self.get("voice/status").await
    }
    /// Ditado: WAV PCM16 mono 16 kHz → `{text, secs, usd}` (Whisper no servidor).
    pub async fn transcribe(&self, wav: Vec<u8>, lang: Option<&str>) -> ApiResult {
        let url = format!(
            "{}{}",
            self.url("voice/transcribe"),
            query_string(&[("lang", lang.unwrap_or_default().to_string())])
        );
        Self::finish(
            self.http
                .post(url)
                .bearer_auth(&self.token)
                .header("content-type", "audio/wav")
                .body(wav)
                .send()
                .await,
        )
        .await
    }
    /// Resposta (Markdown) → roteiro falável `{ summary, usd }` (OpenAI no servidor).
    pub async fn voice_summary(&self, text: &str) -> ApiResult {
        self.post("voice/summary", Some(json!({ "text": text })))
            .await
    }
    /// Rascunho → prompt claro `{ prompt, usd }` (OpenAI no servidor). Não grava nada.
    pub async fn refine_prompt(&self, text: &str) -> ApiResult {
        self.post("prompt/refine", Some(json!({ "text": text })))
            .await
    }
    /// Texto → PCM16 LE mono (taxa no header `X-Sample-Rate`, 24 kHz) sintetizado
    /// no servidor com a voz do módulo. Devolve `(taxa, pcm)`.
    pub async fn voice_tts(&self, text: &str) -> Result<(u32, Vec<u8>), String> {
        let resp = self
            .http
            .post(self.url("voice/tts"))
            .bearer_auth(&self.token)
            .json(&json!({ "text": text }))
            .send()
            .await
            .map_err(|e| transport_error(&e))?;
        let status = resp.status();
        let rate = resp
            .headers()
            .get("x-sample-rate")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(24_000);
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes).to_string();
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        Ok((rate, bytes.to_vec()))
    }
    /// Leitura **literal** em streaming (`POST /api/voice/read`): o servidor
    /// manda PCM16 LE mono conforme a OpenAI gera. `on` recebe primeiro
    /// [`VoiceRead::Rate`] (taxa, do header `X-Sample-Rate`) e depois cada
    /// pedaço de áudio; devolve a taxa ao terminar. `cancel` ligado interrompe
    /// a leitura (a conexão fecha e o servidor para de pedir áudio).
    pub async fn voice_read(
        &self,
        text: &str,
        cancel: Arc<std::sync::atomic::AtomicBool>,
        mut on: impl FnMut(VoiceRead) + Send,
    ) -> Result<u32, String> {
        use std::sync::atomic::Ordering;
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut resp = self
            .http
            .post(self.url("voice/read"))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(3600))
            .json(&json!({ "text": text }))
            .send()
            .await
            .map_err(|e| transport_error(&e))?;
        let status = resp.status();
        if !status.is_success() {
            let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&bytes).to_string();
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(msg);
        }
        let rate = resp
            .headers()
            .get("x-sample-rate")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(24_000);
        on(VoiceRead::Rate(rate));
        let mut got = 0usize;
        // No navegador a resposta é lida como fluxo (`fetch` não tem `chunk`).
        #[cfg(target_arch = "wasm32")]
        let mut body = {
            use futures::StreamExt;
            resp.bytes_stream().boxed_local()
        };
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelado".into());
            }
            #[cfg(target_arch = "wasm32")]
            let next = {
                use futures::StreamExt;
                body.next().await.transpose()
            };
            #[cfg(not(target_arch = "wasm32"))]
            let next = resp.chunk().await;
            match next {
                Ok(Some(b)) => {
                    got += b.len();
                    on(VoiceRead::Pcm(b));
                }
                Ok(None) => break,
                Err(e) => {
                    return Err(if got == 0 {
                        transport_error(&e)
                    } else {
                        format!("áudio interrompido: {e}")
                    })
                }
            }
        }
        if got < 2 {
            return Err("o servidor não devolveu áudio".into());
        }
        Ok(rate)
    }
    pub async fn voice_transcripts(&self, query: &[(&str, String)]) -> ApiResult {
        self.get_q("voice/transcripts", query).await
    }
    pub async fn wa_status(&self) -> ApiResult {
        self.get("whatsapp/status").await
    }
    pub async fn wa_pair(&self, body: Option<Value>) -> ApiResult {
        self.post("whatsapp/pair", body).await
    }
    pub async fn wa_unlink(&self, body: Option<Value>) -> ApiResult {
        self.post("whatsapp/unlink", body).await
    }
    pub async fn wa_reconnect(&self, body: Option<Value>) -> ApiResult {
        self.post("whatsapp/reconnect", body).await
    }
    pub async fn wa_account_patch(&self, account_id: &str, body: Value) -> ApiResult {
        self.patch(&format!("whatsapp/accounts/{account_id}"), body)
            .await
    }
    pub async fn google_accounts(&self) -> ApiResult {
        self.get("google/accounts").await
    }
    pub async fn google_connect(&self, body: Option<Value>) -> ApiResult {
        self.post("google/connect", body).await
    }
    pub async fn google_callback(&self, state: &str, code: &str) -> ApiResult {
        self.post(
            "google/callback",
            Some(json!({ "state": state, "code": code })),
        )
        .await
    }
    pub async fn google_reauthorize(&self, account: &str, body: Option<Value>) -> ApiResult {
        self.post(&format!("google/accounts/{account}/reauthorize"), body)
            .await
    }
    pub async fn google_disconnect(&self, account: &str) -> ApiResult {
        self.delete(&format!("google/accounts/{account}")).await
    }
    pub async fn google_calendars(&self, query: &[(&str, String)]) -> ApiResult {
        self.get_q("google/calendars", query).await
    }
    pub async fn google_calendars_refresh(&self) -> ApiResult {
        self.post("google/calendars/refresh", None).await
    }
    pub async fn google_calendar_flags(
        &self,
        account: &str,
        calendar_id: &str,
        body: Value,
    ) -> ApiResult {
        self.put(&format!("google/calendars/{account}/{calendar_id}"), body)
            .await
    }

    // ----- eventos -----

    /// Mantém o WS `/api/events` aberto, reconectando com recuo (1 s → 10 s).
    /// Cada evento vai para `sink`; `wake` é chamado depois de cada entrega
    /// (o app usa para `request_repaint`). Termina quando `sink` falha.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn spawn_events(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        sink: std::sync::mpsc::Sender<ClientEvent>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        rt.spawn(async move {
            let mut backoff = Duration::from_secs(1);
            loop {
                let url = format!("{}/api/events?token={}", me.ws_base(), me.token);
                match me.connect_ws(&url).await {
                    Ok(mut ws) => {
                        backoff = Duration::from_secs(1);
                        if sink.send(ClientEvent::Connected).is_err() {
                            return;
                        }
                        wake();
                        let reason = loop {
                            match ws.next().await {
                                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => {
                                    match serde_json::from_str::<Event>(t.as_str()) {
                                        Ok(ev) => {
                                            if sink.send(ClientEvent::Event(ev)).is_err() {
                                                return;
                                            }
                                            wake();
                                        }
                                        Err(e) => tracing::debug!(error = %e, "evento desconhecido ignorado"),
                                    }
                                }
                                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => {
                                    break "conexão fechada".to_string()
                                }
                                Some(Ok(_)) => {}
                                Some(Err(e)) => break e.to_string(),
                            }
                        };
                        if sink.send(ClientEvent::Disconnected(reason)).is_err() {
                            return;
                        }
                        wake();
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "eventos: sem conexão; tentando de novo");
                        if sink.send(ClientEvent::Disconnected(e.to_string())).is_err() {
                            return;
                        }
                        wake();
                    }
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        })
    }
}

/// `?a=1&b=x%20y` (vazio quando não há valores); codifica tudo fora de
/// `A-Za-z0-9-_.~`.
/// Prazo de download/upload de backup (com a base de conhecimento são GBs).
const LONG_TRANSFER: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

/// O que é opcional no backup (`GET /api/backup`).
#[derive(Debug, Clone, Copy, Default)]
pub struct BackupOptions {
    pub browser: bool,
    pub whatsapp: bool,
    /// A pasta da base de conhecimento.
    pub kb: bool,
    /// Com `kb`: também o que o git ignora (caches, `node_modules`…).
    pub kb_all: bool,
}

pub fn query_string(query: &[(&str, String)]) -> String {
    let mut out = String::new();
    for (k, v) in query.iter().filter(|(_, v)| !v.is_empty()) {
        out.push(if out.is_empty() { '?' } else { '&' });
        out.push_str(&percent_encode(k));
        out.push('=');
        out.push_str(&percent_encode(v));
    }
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// O navegador não lê nem grava arquivos por caminho.
#[cfg(target_arch = "wasm32")]
const NO_DISK: &str = "indisponível no navegador (precisa de acesso a arquivos)";

#[cfg(target_arch = "wasm32")]
fn transport_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "tempo esgotado".to_string()
    } else if e.is_request() {
        "sem conexão com o servidor".to_string()
    } else {
        e.to_string()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn transport_error(e: &reqwest::Error) -> String {
    if e.is_connect() {
        "sem conexão com o servidor".to_string()
    } else if e.is_timeout() {
        "tempo esgotado".to_string()
    } else {
        e.to_string()
    }
}
