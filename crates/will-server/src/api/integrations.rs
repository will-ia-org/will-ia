use super::{bad, internal, ApiResult, App};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde_json::{json, Value};

// ---------- Telegram ----------

#[derive(serde::Deserialize, Default)]
pub struct TgTest {
    pub token: Option<String>,
}

pub async fn telegram_test(
    State(state): State<App>,
    body: Option<Json<TgTest>>,
) -> ApiResult<Value> {
    #[cfg(feature = "telegram")]
    {
        use secrecy::ExposeSecret;
        let token = match body
            .and_then(|b| b.0.token)
            .filter(|t| !t.trim().is_empty())
        {
            Some(t) => t,
            None => state
                .secrets
                .get("telegram_bot_token")
                .await
                .ok()
                .flatten()
                .map(|s| s.expose_secret().to_string())
                .ok_or_else(|| bad("token do bot não configurado"))?,
        };
        match will_telegram::test_bot_token(token.trim()).await {
            Ok(v) => {
                tracing::info!(
                    bot = v.get("username").and_then(|u| u.as_str()).unwrap_or(""),
                    "teste do bot do Telegram: ok"
                );
                Ok(Json(
                    json!({ "ok": true, "username": v.get("username"), "id": v.get("id"), "first_name": v.get("first_name") }),
                ))
            }
            Err(e) => {
                tracing::warn!(error = %crate::logging::redact(&e), "teste do bot do Telegram: falhou");
                Ok(Json(json!({ "ok": false, "error": e })))
            }
        }
    }
    #[cfg(not(feature = "telegram"))]
    {
        let _ = (state, body);
        Err(bad("módulo Telegram não compilado"))
    }
}

pub async fn telegram_status(State(state): State<App>) -> ApiResult<Value> {
    #[cfg(feature = "telegram")]
    {
        let m = state.telegram.read().await.clone();
        match m {
            Some(m) => Ok(Json(
                json!({ "status": m.status(), "threads": m.thread_status_rows().await, "mirror": m.forum_state() }),
            )),
            None => Ok(Json(
                json!({ "status": state.module_status.read().get(&will_core::Module::Telegram), "threads": [] }),
            )),
        }
    }
    #[cfg(not(feature = "telegram"))]
    {
        let _ = state;
        Ok(Json(json!({ "threads": [] })))
    }
}

/// Botão "Sincronizar threads": cada thread do app vira um tópico no fórum.
pub async fn telegram_sync_threads(State(state): State<App>) -> ApiResult<Value> {
    let v = state.host().sync_threads_to_telegram().await.map_err(bad)?;
    tracing::info!(
        created = v.get("created").and_then(|c| c.as_u64()).unwrap_or(0),
        failed = v.get("failed").and_then(|c| c.as_u64()).unwrap_or(0),
        "threads do app sincronizadas com o Telegram"
    );
    Ok(Json(v))
}

// ---------- Voz ----------

/// Sessão de voz do usuário que chamou (uma por usuário, `docs/26` etapa 6).
fn rt(state: &App, me: &will_core::Principal) -> std::sync::Arc<will_realtime::RealtimeManager> {
    crate::modules::voice_manager_for(state, &me.username)
}

/// Respeita `max_sessions` contando as sessões ativas de **outros** usuários.
fn check_capacity(state: &App, me: &will_core::Principal) -> Result<(), super::ApiError> {
    let max = state.settings.read().realtime.max_sessions.max(1) as usize;
    let mine_active = state
        .voice
        .read()
        .get(&me.username)
        .map(|m| m.is_active())
        .unwrap_or(false);
    let active = crate::modules::active_voice_sessions(state);
    if !mine_active && active >= max {
        return Err(bad(format!(
            "limite de {max} sessão(ões) de voz simultânea(s) atingido; tente mais tarde"
        )));
    }
    Ok(())
}

pub async fn voice_start(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
) -> ApiResult<Value> {
    check_capacity(&state, &me)?;
    let r = rt(&state, &me);
    r.start().await.map_err(|e| {
        tracing::warn!(user = %me.username, error = %e, "sessão de voz não iniciou");
        bad(e)
    })?;
    tracing::info!(user = %me.username, "sessão de voz iniciada");
    crate::modules::recompute_realtime_status(&state);
    Ok(Json(
        json!({ "ok": true, "active": true, "user": me.username }),
    ))
}

pub async fn voice_stop(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
) -> ApiResult<Value> {
    let r = rt(&state, &me);
    r.stop().await;
    tracing::info!(user = %me.username, "sessão de voz encerrada");
    crate::modules::recompute_realtime_status(&state);
    Ok(Json(
        json!({ "ok": true, "active": false, "user": me.username }),
    ))
}

pub async fn voice_toggle(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
) -> ApiResult<Value> {
    let r = rt(&state, &me);
    if !r.is_active() {
        check_capacity(&state, &me)?;
    }
    let active = r.toggle().await.map_err(|e| {
        tracing::warn!(user = %me.username, error = %e, "alternar sessão de voz falhou");
        bad(e)
    })?;
    tracing::info!(user = %me.username, active, "sessão de voz alternada");
    crate::modules::recompute_realtime_status(&state);
    Ok(Json(
        json!({ "ok": true, "active": active, "user": me.username }),
    ))
}

/// Status da **minha** sessão + resumo das outras (quem está falando).
pub async fn voice_status(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
) -> ApiResult<Value> {
    let settings = state.settings().realtime;
    let mut v = match state.voice.read().get(&me.username) {
        Some(r) => r.status(),
        None => json!({
            "active": false,
            "state": "stopped",
            "enabled": settings.enabled,
            "has_api_key": state.voice_key.read().is_some(),
            "model": settings.model,
            "activation": settings.activation,
        }),
    };
    let sessions: Vec<Value> = state
        .voice
        .read()
        .iter()
        .map(|(u, m)| {
            let st = m.status();
            json!({ "user": u, "active": m.is_active(), "state": st["state"] })
        })
        .collect();
    if let Some(o) = v.as_object_mut() {
        o.insert("user".into(), json!(me.username));
        o.insert("sessions".into(), json!(sessions));
        o.insert("max_sessions".into(), json!(settings.max_sessions));
        o.insert(
            "active_sessions".into(),
            json!(crate::modules::active_voice_sessions(&state)),
        );
    }
    Ok(Json(v))
}

#[derive(serde::Deserialize)]
pub struct Limit {
    pub limit: Option<i64>,
}

#[derive(serde::Deserialize, Default)]
pub struct TranscribeQuery {
    /// Idioma ISO-639-1 (ex.: `pt`); vazio = detecção automática.
    pub lang: Option<String>,
}

/// `POST /api/voice/transcribe` com o corpo em WAV (PCM16 mono): ditado do
/// campo de mensagem. Usa a chave da OpenAI do módulo de voz (Whisper) e
/// devolve `{text}`; registra custo estimado (US$ 0,006/min) em `ai_costs`.
pub async fn voice_transcribe(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
    Query(q): Query<TranscribeQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Value> {
    if !state.settings().realtime.enabled {
        return Err(bad("módulo de voz desligado"));
    }
    let key = crate::modules::openai_key(&state)
        .await
        .ok_or_else(|| bad("sem chave da OpenAI (Configurações → Voz)"))?;
    if body.len() < 2_000 {
        return Err(bad("áudio curto demais"));
    }
    let secs = (body.len().saturating_sub(44)) as f64 / 32_000.0; // 16 kHz · 16 bits · mono
    let mut form = reqwest::multipart::Form::new()
        .text("model", "whisper-1")
        .text("response_format", "json")
        .part(
            "file",
            reqwest::multipart::Part::bytes(body.to_vec())
                .file_name("audio.wav")
                .mime_str("audio/wav")
                .map_err(|e| super::internal(e.to_string()))?,
        );
    if let Some(l) = q.lang.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
        form = form.text("language", l.to_string());
    }
    use secrecy::ExposeSecret;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(90))
        .build()
        .map_err(|e| super::internal(e.to_string()))?;
    let resp = client
        .post("https://api.openai.com/v1/audio/transcriptions")
        .bearer_auth(key.expose_secret())
        .multipart(form)
        .send()
        .await
        .map_err(|e| super::internal(format!("OpenAI: {e}")))?;
    let status = resp.status();
    let v: Value = resp
        .json()
        .await
        .map_err(|e| super::internal(format!("OpenAI: resposta inválida: {e}")))?;
    if !status.is_success() {
        let msg = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("falha na transcrição")
            .to_string();
        return Err(bad(format!("OpenAI {status}: {msg}")));
    }
    let text = v
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let usd = secs / 60.0 * 0.006;
    let rec = will_storage::costs::NewAiCost {
        source: "voice_stt".into(),
        r#ref: Some(format!("user:{}", me.username)),
        model: Some("whisper-1".into()),
        units: json!({ "audio_secs": secs.round() as i64 }),
        usd,
        estimated: true,
        duration_secs: Some(secs.round() as i64),
        note: Some(format!("ditado de {}", me.username)),
    };
    let _ = state.storage.add_ai_cost(&rec).await;
    Ok(Json(json!({ "text": text, "secs": secs, "usd": usd })))
}

/// Corpo de `POST /api/voice/summary` e `/api/voice/tts`.
#[derive(Debug, serde::Deserialize)]
pub struct SpeechBody {
    pub text: String,
    /// Só no `tts`: voz da OpenAI; ausente = `realtime.voice` das configurações.
    #[serde(default)]
    pub voice: Option<String>,
}

/// Chave da OpenAI do módulo de voz, exigindo o módulo ligado (mesma regra do ditado).
async fn speech_openai(state: &App) -> Result<will_realtime::openai::OpenAi, super::ApiError> {
    if !state.settings().realtime.enabled {
        return Err(bad("módulo de voz desligado"));
    }
    let key = crate::modules::openai_key(state)
        .await
        .ok_or_else(|| bad("sem chave da OpenAI (Configurações → Voz)"))?;
    Ok(will_realtime::openai::OpenAi::new(key))
}

/// Voz do TTS: a pedida na chamada, senão a da seção "Ouvir (TTS)", senão a
/// da sessão de voz (`realtime.voice`).
fn speak_voice(
    requested: Option<String>,
    cfg: &will_core::settings::SpeakSummarySettings,
    state: &App,
) -> String {
    requested
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| Some(cfg.voice.trim().to_string()).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| state.settings().realtime.voice.clone())
}

/// Configuração do "ouvir resumo" (Configurações → Voz), exigindo-o habilitado.
fn speak_summary_cfg(
    state: &App,
) -> Result<will_core::settings::SpeakSummarySettings, super::ApiError> {
    let cfg = state.settings().realtime.summary;
    if !cfg.enabled {
        return Err(bad("ouvir resumo desligado (Configurações → Voz)"));
    }
    Ok(cfg)
}

/// `POST /api/voice/summary { text }`: transforma uma resposta (Markdown) num
/// **roteiro falável** — fluido, sem código/URLs/marcação — para o "ouvir
/// resumo" do app. Usa a chave da OpenAI do módulo de voz; devolve
/// `{ summary, usd }` e registra custo estimado em `ai_costs` (`voice_summary`).
pub async fn voice_summary(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
    Json(b): Json<SpeechBody>,
) -> ApiResult<Value> {
    let text = b.text.trim();
    if text.is_empty() {
        return Err(bad("texto vazio"));
    }
    let ai = speech_openai(&state).await?;
    let cfg = speak_summary_cfg(&state)?;
    let sum = ai
        .audible_summary_with(text, &cfg.model, &cfg.prompt)
        .await
        .map_err(|e| bad(format!("OpenAI: {e}")))?;
    if sum.script.is_empty() {
        return Err(bad("a OpenAI não devolveu um resumo"));
    }
    let usd = sum.usd();
    let rec = will_storage::costs::NewAiCost {
        source: "voice_summary".into(),
        r#ref: Some(format!("user:{}", me.username)),
        model: Some(cfg.model.clone()),
        units: json!({
            "prompt_tokens": sum.prompt_tokens,
            "completion_tokens": sum.completion_tokens,
        }),
        usd,
        estimated: true,
        duration_secs: None,
        note: Some(format!("resumo falável para {}", me.username)),
    };
    let _ = state.storage.add_ai_cost(&rec).await;
    Ok(Json(json!({ "summary": sum.script, "usd": usd })))
}

/// Instrução de sistema do "Melhorar" do editor de prompt da thread.
const REFINE_PROMPT_SYSTEM: &str = "Você transforma um rascunho (muitas vezes ditado por voz, \
desorganizado, com repetições e vícios de fala) em um PROMPT DE SISTEMA excelente para um \
assistente de IA.\n\
\n\
Como escrever:\n\
- Preserve a intenção e TODAS as exigências do rascunho. Não invente regras, fatos, \
  ferramentas ou restrições que o autor não disse.\n\
- Escreva no mesmo idioma do rascunho, em instruções diretas e afirmativas (\"Você é…\", \
  \"Responda…\", \"Nunca…\"), sem rodeios e sem repetir a mesma ideia.\n\
- Divida em SEÇÕES CURTAS em Markdown, cada uma com um título `## ` e itens `- ` de uma \
  linha. Use só as seções que o rascunho justificar, nesta ordem: `## Papel` (quem o \
  assistente é), `## Objetivo` (o que deve alcançar), `## Como responder` (tom, formato, \
  tamanho, idioma), `## Regras` (o que fazer e o que nunca fazer), `## Contexto` (fatos \
  do rascunho úteis ao trabalho). Se o autor citou outros temas, crie uma seção própria com \
  título claro.\n\
- Rascunho pequeno = prompt pequeno: poucas seções, sem encher linguiça.\n\
- Remova hesitações (\"então\", \"tipo\", \"né\", \"ahn\") e corrija erros de transcrição \
  evidentes; mantenha nomes próprios e termos técnicos como foram ditos.\n\
- Frases curtas, uma instrução por item, linguagem concreta (nada vago como \"seja bom\").\n\
\n\
Saída: SOMENTE o texto do prompt, sem comentários, sem introdução, sem \"Prompt:\" e sem \
cercas de código. No máximo 6000 caracteres.";

/// `POST /api/prompt/refine { text }`: reescreve o rascunho do prompt da thread
/// num prompt claro (OpenAI, modelo do "ouvir resumo"). **Não grava nada**: devolve
/// `{ prompt, usd }` e a tela decide. Custo estimado em `ai_costs` (`prompt_refine`).
pub async fn prompt_refine(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
    Json(b): Json<SpeechBody>,
) -> ApiResult<Value> {
    let text = b.text.trim();
    if text.is_empty() {
        return Err(bad("texto vazio"));
    }
    let ai = speech_openai(&state).await?;
    let model = state.settings().realtime.summary.model;
    let out = ai
        .chat_summary(text, &model, REFINE_PROMPT_SYSTEM, 12_000)
        .await
        .map_err(|e| bad(format!("OpenAI: {e}")))?;
    if out.script.is_empty() {
        return Err(bad("a OpenAI não devolveu um prompt"));
    }
    let usd = out.usd();
    let rec = will_storage::costs::NewAiCost {
        source: "prompt_refine".into(),
        r#ref: Some(format!("user:{}", me.username)),
        model: Some(model),
        units: json!({
            "prompt_tokens": out.prompt_tokens,
            "completion_tokens": out.completion_tokens,
        }),
        usd,
        estimated: true,
        duration_secs: None,
        note: Some(format!("prompt da thread melhorado para {}", me.username)),
    };
    let _ = state.storage.add_ai_cost(&rec).await;
    Ok(Json(json!({ "prompt": out.script, "usd": usd })))
}

/// `POST /api/voice/tts { text, voice? }`: sintetiza o texto com a voz do
/// módulo (`realtime.voice`) e devolve **PCM16 LE mono 24 kHz** sem cabeçalho
/// (`audio/L16; rate=24000`, header `X-Sample-Rate`). Custo estimado por
/// caractere em `ai_costs` (`voice_tts`).
pub async fn voice_tts(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
    Json(b): Json<SpeechBody>,
) -> Result<axum::response::Response, super::ApiError> {
    use axum::response::IntoResponse;
    let text = b.text.trim().to_string();
    if text.is_empty() {
        return Err(bad("texto vazio"));
    }
    let ai = speech_openai(&state).await?;
    let cfg = speak_summary_cfg(&state)?;
    let voice = speak_voice(b.voice, &cfg, &state);
    let pcm = ai
        .synthesize_pcm(&text, &cfg.tts_model, &voice, cfg.speed)
        .await
        .map_err(|e| bad(format!("OpenAI: {e}")))?;
    if pcm.len() < 2 {
        return Err(bad("a OpenAI não devolveu áudio"));
    }
    let chars = text.chars().count();
    let secs = pcm.len() as f64 / (will_realtime::openai::TTS_PCM_RATE as f64 * 2.0);
    let usd = will_realtime::openai::tts_usd(chars);
    let rec = will_storage::costs::NewAiCost {
        source: "voice_tts".into(),
        r#ref: Some(format!("user:{}", me.username)),
        model: Some(cfg.tts_model.clone()),
        units: json!({ "chars": chars, "audio_secs": secs.round() as i64 }),
        usd,
        estimated: true,
        duration_secs: Some(secs.round() as i64),
        note: Some(format!("leitura de resumo para {}", me.username)),
    };
    let _ = state.storage.add_ai_cost(&rec).await;
    let rate = will_realtime::openai::TTS_PCM_RATE;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                format!("audio/L16; rate={rate}"),
            ),
            (
                axum::http::HeaderName::from_static("x-sample-rate"),
                rate.to_string(),
            ),
        ],
        pcm,
    )
        .into_response())
}

/// `POST /api/voice/read { text, voice? }`: lê o texto **literalmente** (só a
/// marcação do Markdown sai; nada é resumido) e devolve o áudio em
/// **streaming**: PCM16 LE mono 24 kHz sem cabeçalho (`audio/L16;
/// rate=24000`, header `X-Sample-Rate`), em pedaços conforme a OpenAI gera —
/// o app começa a tocar em segundos. Textos acima do teto da API são partidos
/// em parágrafos/frases ([`will_core::speech::tts_chunks`]) e sintetizados em
/// sequência na mesma resposta. Usa `realtime.summary.tts_model`/`voice`/
/// `speed`; não depende de `realtime.summary.enabled`. Custo estimado por
/// caractere em `ai_costs` (`voice_read`), gravado ao fim — inclusive quando o
/// cliente desliga no meio (os pedaços já pedidos à OpenAI são cobrados).
pub async fn voice_read(
    State(state): State<App>,
    axum::extract::Extension(me): axum::extract::Extension<will_core::Principal>,
    Json(b): Json<SpeechBody>,
) -> Result<axum::response::Response, super::ApiError> {
    use futures::StreamExt;
    let text = will_core::speech::speakable_literal(&b.text);
    if text.is_empty() {
        return Err(bad("texto vazio"));
    }
    let ai = speech_openai(&state).await?;
    let cfg = state.settings().realtime.summary;
    let voice = speak_voice(b.voice, &cfg, &state);
    let chunks = will_core::speech::tts_chunks(&text, will_core::speech::TTS_CHUNK_CHARS);
    let rate = will_realtime::openai::TTS_PCM_RATE;
    let model = cfg.tts_model.clone();
    let speed = cfg.speed;
    let n_chunks = chunks.len();
    // O primeiro pedaço é pedido ANTES de responder: erro de parâmetro/chave/
    // cota vira 400 com o texto da OpenAI (como em `voice_tts`), em vez de um
    // stream quebrado depois do 200.
    let mut rest = chunks.into_iter();
    let first = rest.next().ok_or_else(|| bad("texto vazio"))?;
    let first_stream = ai
        .synthesize_pcm_stream(&first, &model, &voice, speed)
        .await
        .map_err(|e| bad(format!("OpenAI: {e}")))?;
    let rest: Vec<String> = rest.collect();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(64);
    let storage = state.storage.clone();
    let user = me.username.clone();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        // só conta caracteres de pedaços que a OpenAI aceitou sintetizar
        let mut chars = first.chars().count();
        let mut bytes_total = 0usize;
        let mut outcome = "ok";
        let mut stream = Box::pin(first_stream);
        let mut next = 0usize;
        'outer: loop {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(b) => {
                        bytes_total += b.len();
                        if tx.send(Ok(b)).await.is_err() {
                            outcome = "cancelado";
                            break 'outer;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, chunk = next + 1, of = n_chunks, "leitura em voz: stream interrompido");
                        let _ = tx.send(Err(std::io::Error::other(e))).await;
                        outcome = "erro";
                        break 'outer;
                    }
                }
            }
            let Some(chunk) = rest.get(next) else {
                break;
            };
            next += 1;
            match ai.synthesize_pcm_stream(chunk, &model, &voice, speed).await {
                Ok(s) => {
                    chars += chunk.chars().count();
                    stream = Box::pin(s);
                }
                Err(e) => {
                    tracing::warn!(error = %e, chunk = next + 1, of = n_chunks, "leitura em voz: TTS falhou");
                    let _ = tx.send(Err(std::io::Error::other(e))).await;
                    outcome = "erro";
                    break;
                }
            }
        }
        let secs = bytes_total as f64 / (rate as f64 * 2.0);
        tracing::info!(
            user = %user,
            chunks = n_chunks,
            chars,
            audio_secs = secs.round() as i64,
            duration_ms = started.elapsed().as_millis() as u64,
            outcome,
            "leitura em voz (literal)"
        );
        if chars == 0 {
            return;
        }
        let usd = will_realtime::openai::tts_usd(chars);
        let rec = will_storage::costs::NewAiCost {
            source: "voice_read".into(),
            r#ref: Some(format!("user:{user}")),
            model: Some(model),
            units: json!({ "chars": chars, "audio_secs": secs.round() as i64, "chunks": n_chunks }),
            usd,
            estimated: true,
            duration_secs: Some(secs.round() as i64),
            note: Some(format!("leitura literal para {user} ({outcome})")),
        };
        let _ = storage.add_ai_cost(&rec).await;
    });
    let body = axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(
            axum::http::header::CONTENT_TYPE,
            format!("audio/L16; rate={rate}"),
        )
        .header("x-sample-rate", rate.to_string())
        .header("x-tts-chunks", n_chunks.to_string())
        .body(body)
        .map_err(|e| internal(e.to_string()))
}

pub async fn voice_transcripts(
    State(state): State<App>,
    Query(q): Query<Limit>,
) -> ApiResult<Value> {
    Ok(Json(json!(
        state
            .storage
            .list_voice_transcripts(q.limit.unwrap_or(100).min(1000))
            .await?
    )))
}

// ---------- WhatsApp ----------

#[derive(serde::Deserialize, Default)]
pub struct WaChatsQuery {
    pub account: Option<String>,
    pub q: Option<String>,
    pub limit: Option<i64>,
}

/// `GET /api/whatsapp/chats?account=&q=&limit=`: contas pareadas e conversas
/// do índice local (para o seletor de contatos das triggers). Com `q`, busca
/// por nome de chat e por contato (nome/telefone).
pub async fn wa_chats(State(state): State<App>, Query(q): Query<WaChatsQuery>) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let m = state.whatsapp.read().await.clone();
        let Some(m) = m else {
            return Ok(Json(json!({ "accounts": [], "chats": [] })));
        };
        let limit = q.limit.unwrap_or(200).clamp(1, 1000);
        let needle = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mut accounts = Vec::new();
        let mut chats = Vec::new();
        for acc in m.accounts() {
            if let Some(a) = q.account.as_deref().filter(|a| !a.is_empty()) {
                if a != acc.id {
                    continue;
                }
            }
            accounts.push(json!({ "id": acc.id, "label": acc.label(), "phone": acc.phone() }));
            let mut seen = std::collections::HashSet::new();
            match needle {
                None => {
                    let list = state
                        .storage
                        .wa_list_chats(&acc.id, "", limit)
                        .await
                        .unwrap_or_default();
                    let jids: Vec<String> = list.iter().map(|c| c.jid.clone()).collect();
                    let phones = state
                        .storage
                        .wa_contact_phones(&acc.id, &jids)
                        .await
                        .unwrap_or_default();
                    for c in list {
                        if seen.insert(c.jid.clone()) {
                            // índice de contatos → JID de telefone → o que o
                            // módulo aprendeu das mensagens (LID sem contato salvo)
                            let phone = phones
                                .get(&c.jid)
                                .cloned()
                                .or_else(|| {
                                    c.jid.strip_suffix("@s.whatsapp.net").map(|p| p.to_string())
                                })
                                .or_else(|| {
                                    m.chat_label(Some(&acc.id), &c.jid).and_then(|l| l.phone)
                                });
                            chats.push(json!({ "account_id": c.account_id, "jid": c.jid, "name": c.name, "is_group": c.is_group, "last_message_at": c.last_message_at, "phone": phone }));
                        }
                    }
                }
                Some(n) => {
                    // chats pelo nome, já com o telefone (o JID de uma
                    // conversa costuma ser um LID, que não traz o número)
                    let found = state
                        .storage
                        .wa_find_chat_by_name(&acc.id, n)
                        .await
                        .unwrap_or_default();
                    let jids: Vec<String> = found.iter().map(|c| c.jid.clone()).collect();
                    let phones = state
                        .storage
                        .wa_contact_phones(&acc.id, &jids)
                        .await
                        .unwrap_or_default();
                    for c in found {
                        if seen.insert(c.jid.clone()) {
                            // índice de contatos → JID de telefone → o que o
                            // módulo aprendeu das mensagens (LID sem contato salvo)
                            let phone = phones
                                .get(&c.jid)
                                .cloned()
                                .or_else(|| {
                                    c.jid.strip_suffix("@s.whatsapp.net").map(|p| p.to_string())
                                })
                                .or_else(|| {
                                    m.chat_label(Some(&acc.id), &c.jid).and_then(|l| l.phone)
                                });
                            chats.push(json!({ "account_id": c.account_id, "jid": c.jid, "name": c.name, "is_group": c.is_group, "last_message_at": c.last_message_at, "phone": phone }));
                        }
                    }
                    for c in state
                        .storage
                        .wa_search_contacts(&acc.id, Some(n), limit)
                        .await
                        .unwrap_or_default()
                    {
                        if seen.insert(c.jid.clone()) {
                            let name = c.name.clone().or(c.push_name.clone()).or(c.phone.clone());
                            chats.push(json!({ "account_id": c.account_id, "jid": c.jid, "name": name, "is_group": false, "phone": c.phone }));
                        }
                    }
                }
            }
        }
        Ok(Json(json!({ "accounts": accounts, "chats": chats })))
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = (state, q);
        Ok(Json(json!({ "accounts": [], "chats": [] })))
    }
}

pub async fn wa_status(State(state): State<App>) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let m = state.whatsapp.read().await.clone();
        match m {
            Some(m) => Ok(Json(m.status().await)),
            None => Ok(Json(
                json!({ "enabled": false, "accounts": [], "state": "disabled" }),
            )),
        }
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = state;
        Ok(Json(
            json!({ "state": "unavailable", "detail": "módulo WhatsApp não compilado" }),
        ))
    }
}

#[cfg(feature = "whatsapp")]
async fn wa(state: &App) -> Result<std::sync::Arc<will_whatsapp::WhatsAppModule>, super::ApiError> {
    state
        .whatsapp
        .read()
        .await
        .clone()
        .ok_or_else(|| bad("módulo WhatsApp não inicializado"))
}

#[derive(serde::Deserialize, Default)]
pub struct PairBody {
    /// Conta existente a (re)parear; ausente → cria uma conta nova.
    pub account_id: Option<String>,
    /// Pareamento por código (telefone com DDI); ausente → QR.
    pub phone: Option<String>,
    /// Rótulo da conta nova (padrão "Conta N", trocado pelo nome do perfil ao conectar).
    pub label: Option<String>,
}

pub async fn wa_pair(State(state): State<App>, body: Option<Json<PairBody>>) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let s = state.settings().whatsapp;
        let m = wa(&state).await?;
        if !s.enabled {
            return Err(bad("habilite o módulo WhatsApp e salve antes de parear"));
        }
        let b = body.map(|b| b.0).unwrap_or_default();
        let phone = b
            .phone
            .filter(|p| !p.trim().is_empty())
            .map(|p| p.chars().filter(|c| c.is_ascii_digit()).collect::<String>());
        let by_code = phone.is_some();
        let account_id = m.pair(b.account_id, phone, b.label).await.map_err(|e| {
            tracing::warn!(error = %e, "pareamento do WhatsApp não iniciou");
            bad(e)
        })?;
        tracing::info!(account_id = %account_id, by_code, "pareamento do WhatsApp iniciado");
        crate::modules::sync_whatsapp_accounts(&state, &m).await;
        state.set_module_status(will_core::Module::WhatsApp, m.module_status());
        Ok(Json(json!({ "ok": true, "account_id": account_id })))
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = (state, body);
        Err(bad("módulo WhatsApp não compilado"))
    }
}

#[derive(serde::Deserialize)]
pub struct UnlinkBody {
    pub account_id: String,
    /// Apaga o índice local da conta.
    pub clear_index: Option<bool>,
    /// Remove a conta da lista (e das configurações).
    pub remove: Option<bool>,
}

pub async fn wa_unlink(State(state): State<App>, Json(body): Json<UnlinkBody>) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let m = wa(&state).await?;
        m.unlink(
            &body.account_id,
            body.clear_index.unwrap_or(false),
            body.remove.unwrap_or(false),
        )
        .await
        .map_err(|e| {
            tracing::warn!(account_id = %body.account_id, error = %e, "desvincular WhatsApp falhou");
            bad(e)
        })?;
        tracing::info!(
            account_id = %body.account_id,
            clear_index = body.clear_index.unwrap_or(false),
            remove = body.remove.unwrap_or(false),
            "conta do WhatsApp desvinculada"
        );
        crate::modules::sync_whatsapp_accounts(&state, &m).await;
        state.set_module_status(will_core::Module::WhatsApp, m.module_status());
        Ok(Json(json!({ "ok": true })))
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = (state, body);
        Err(bad("módulo WhatsApp não compilado"))
    }
}

#[derive(serde::Deserialize)]
pub struct AccountIdBody {
    pub account_id: String,
}

pub async fn wa_reconnect(
    State(state): State<App>,
    Json(body): Json<AccountIdBody>,
) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let m = wa(&state).await?;
        m.reconnect(&body.account_id).await.map_err(|e| {
            tracing::warn!(account_id = %body.account_id, error = %e, "reconexão do WhatsApp falhou");
            bad(e)
        })?;
        tracing::info!(account_id = %body.account_id, "reconexão do WhatsApp pedida");
        Ok(Json(json!({ "ok": true })))
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = (state, body);
        Err(bad("módulo WhatsApp não compilado"))
    }
}

#[derive(serde::Deserialize, Default)]
pub struct AccountPatch {
    pub label: Option<String>,
    pub enabled: Option<bool>,
}

/// `PATCH /api/whatsapp/accounts/{id}` — rótulo e/ou ativação de uma conta.
pub async fn wa_account_patch(
    State(state): State<App>,
    Path(id): Path<String>,
    body: Option<Json<AccountPatch>>,
) -> ApiResult<Value> {
    #[cfg(feature = "whatsapp")]
    {
        let m = wa(&state).await?;
        let b = body.map(|b| b.0).unwrap_or_default();
        m.set_account(&id, b.label, b.enabled).await.map_err(bad)?;
        crate::modules::sync_whatsapp_accounts(&state, &m).await;
        state.set_module_status(will_core::Module::WhatsApp, m.module_status());
        let account = m.account(&id).map(|a| a.to_ref());
        Ok(Json(json!({ "ok": true, "account": account })))
    }
    #[cfg(not(feature = "whatsapp"))]
    {
        let _ = (state, id, body);
        Err(bad("módulo WhatsApp não compilado"))
    }
}

// ---------- Google ----------

#[cfg(feature = "google")]
fn google(state: &App) -> Result<std::sync::Arc<will_google::GoogleModule>, super::ApiError> {
    state
        .google
        .read()
        .clone()
        .ok_or_else(|| bad("módulo Google não inicializado"))
}

pub async fn google_accounts(State(state): State<App>) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        let accounts = g.list_accounts().await.map_err(internal)?;
        let out: Vec<Value> = accounts.iter().map(|a| json!({"id": a.id, "email": a.email, "scopes": a.scopes, "status": a.status, "connected_at": a.connected_at, "last_used_at": a.last_used_at})).collect();
        Ok(Json(json!(out)))
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = state;
        Ok(Json(json!([])))
    }
}

#[derive(serde::Deserialize, Default)]
pub struct ConnectBody {
    pub scopes: Option<Vec<String>>,
    pub open_browser: Option<bool>,
    /// Porta de loopback onde o cliente remoto escuta o callback. Quando
    /// presente, o servidor só devolve `auth_url` + `state` e espera o `code`
    /// em `POST /google/callback`.
    pub callback_port: Option<u16>,
}

#[derive(serde::Deserialize, Default)]
pub struct ReauthBody {
    pub open_browser: Option<bool>,
    pub callback_port: Option<u16>,
    /// Escopos lógicos a **acrescentar** (consentimento incremental); os já
    /// concedidos e os exigidos pelos módulos ligados entram sempre.
    pub scopes: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
pub struct GoogleCallbackBody {
    pub state: String,
    pub code: String,
}

pub async fn google_connect(
    State(state): State<App>,
    body: Option<Json<ConnectBody>>,
) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        let b = body.map(|b| b.0).unwrap_or_default();
        let scopes = b
            .scopes
            .unwrap_or_else(|| vec!["calendar".into(), "gmail".into()]);
        let open = b.open_browser.unwrap_or(b.callback_port.is_none());
        let start = g
            .start_connect(scopes.clone(), open, b.callback_port)
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "fluxo OAuth do Google não iniciou");
                bad(e)
            })?;
        tracing::info!(
            ?scopes,
            open_browser = open,
            "fluxo OAuth do Google iniciado"
        );
        Ok(Json(
            json!({ "auth_url": start.auth_url, "state": start.state }),
        ))
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = (state, body);
        Err(bad("módulo Google não compilado"))
    }
}

pub async fn google_reauthorize(
    State(state): State<App>,
    Path(id): Path<String>,
    body: Option<Json<ReauthBody>>,
) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        let b = body.map(|b| b.0).unwrap_or_default();
        let open = b.open_browser.unwrap_or(b.callback_port.is_none());
        let start = g
            .reauthorize(&id, b.scopes.unwrap_or_default(), open, b.callback_port)
            .await
            .map_err(|e| {
                tracing::warn!(account = %id, error = %e, "reautorização do Google não iniciou");
                bad(e)
            })?;
        tracing::info!(account = %id, open_browser = open, "reautorização do Google iniciada");
        Ok(Json(
            json!({ "auth_url": start.auth_url, "state": start.state }),
        ))
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = (state, id, body);
        Err(bad("módulo Google não compilado"))
    }
}

/// Conclui o fluxo OAuth iniciado por um cliente remoto: o app repassa o
/// `code` que recebeu no loopback dele e o servidor faz a troca pelo token.
pub async fn google_callback(
    State(state): State<App>,
    Json(b): Json<GoogleCallbackBody>,
) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        let email = g.complete_flow(&b.state, &b.code).await.map_err(|e| {
            tracing::warn!(error = %e, "fluxo OAuth do Google não concluiu");
            bad(e)
        })?;
        tracing::info!("conta Google conectada pelo callback remoto");
        Ok(Json(json!({ "email": email })))
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = (state, b);
        Err(bad("módulo Google não compilado"))
    }
}

pub async fn google_disconnect(
    State(state): State<App>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        g.disconnect(&id).await.map_err(|e| {
            tracing::warn!(account = %id, error = %e, "desconectar conta Google falhou");
            bad(e)
        })?;
        tracing::info!(account = %id, "conta Google desconectada");
        crate::modules::apply_section(&state, "google").await;
        Ok(Json(json!({ "ok": true })))
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = (state, id);
        Err(bad("módulo Google não compilado"))
    }
}

pub async fn google_calendars(State(state): State<App>) -> ApiResult<Value> {
    let cals = state.storage.list_google_calendars(false).await?;
    let accounts = state
        .storage
        .list_google_accounts()
        .await
        .unwrap_or_default();
    let out: Vec<Value> = cals
        .iter()
        .map(|c| {
            let email = accounts.iter().find(|a| a.id == c.account_id).map(|a| a.email.clone());
            json!({"account": c.account_id, "account_id": c.account_id, "account_email": email, "calendar_id": c.calendar_id, "summary": c.summary, "timezone": c.timezone, "role": c.access_role, "access_role": c.access_role, "color": c.color, "enabled": c.enabled, "default_for_create": c.default_for_create})
        })
        .collect();
    Ok(Json(json!(out)))
}

pub async fn google_calendars_refresh(State(state): State<App>) -> ApiResult<Value> {
    #[cfg(feature = "google")]
    {
        let g = google(&state)?;
        g.refresh_calendars().await.map_err(bad)?;
        google_calendars(State(state)).await
    }
    #[cfg(not(feature = "google"))]
    {
        let _ = state;
        Err(bad("módulo Google não compilado"))
    }
}

#[derive(serde::Deserialize)]
pub struct CalFlags {
    pub enabled: bool,
    pub default_for_create: Option<bool>,
}

pub async fn google_calendar_flags(
    State(state): State<App>,
    Path((account, calendar_id)): Path<(String, String)>,
    Json(b): Json<CalFlags>,
) -> ApiResult<Value> {
    state
        .storage
        .set_google_calendar_flags(
            &account,
            &calendar_id,
            b.enabled,
            b.default_for_create.unwrap_or(false),
        )
        .await?;
    Ok(Json(json!({ "ok": true })))
}
