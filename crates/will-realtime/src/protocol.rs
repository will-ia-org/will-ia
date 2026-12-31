//! Mensagens do protocolo OpenAI Realtime (beta "legacy" e GA).

use serde_json::{json, Value};
use will_core::settings::RealtimeSettings;

/// Variante do payload de `session.update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionVariant {
    /// API beta: `modalities`, `input_audio_format`, `turn_detection` na raiz.
    Legacy,
    /// API GA: `session.type = realtime`, bloco `audio.{input,output}`.
    Ga,
}

impl SessionVariant {
    /// GA primeiro para os modelos `gpt-realtime*`; beta para os demais.
    pub fn preferred_for(model: &str) -> Self {
        if model.starts_with("gpt-realtime") {
            SessionVariant::Ga
        } else {
            SessionVariant::Legacy
        }
    }

    pub fn other(self) -> Self {
        match self {
            SessionVariant::Legacy => SessionVariant::Ga,
            SessionVariant::Ga => SessionVariant::Legacy,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionVariant::Legacy => "legacy",
            SessionVariant::Ga => "ga",
        }
    }
}

pub fn is_push_to_talk(settings: &RealtimeSettings) -> bool {
    settings.activation.eq_ignore_ascii_case("push_to_talk")
}

/// Ferramentas expostas ao modelo de voz.
pub fn tools_spec() -> Value {
    json!([
        {
            "type": "function",
            "name": "search_threads",
            "description": "Busca inteligente de threads (conversas) pelo título e resumo: ignora acentos e maiúsculas, aceita pedaços de palavra, cada palavra da frase vale por si e palavras próximas pesam mais. Devolve as mais relevantes primeiro. Frase vazia = as mais recentes. Só leitura. Cada thread traz a dica do próximo passo opcional (search_messages).",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Frase de busca (palavras ou pedaços de palavras do assunto)." },
                    "limit": { "type": "integer", "description": "Máximo de threads (1 a 15, padrão 6)." }
                },
                "required": ["query"]
            }
        },
        {
            "type": "function",
            "name": "search_messages",
            "description": "Busca inteligente nas mensagens (mesma engine): com `thread`, busca só nela; SEM `thread`, busca em todas as threads e cada mensagem volta com o nome da sua thread. Devolve as mais relevantes primeiro, com um trecho e o message_id. Só leitura. Traz dicas opcionais: message_context para ver o entorno e, numa busca com thread, expandir para todas as threads.",
            "parameters": {
                "type": "object",
                "properties": {
                    "thread": { "type": "string", "description": "Opcional: thread_id (ou prefixo) ou título, vindo de search_threads. Omita para buscar em todas as threads." },
                    "query": { "type": "string", "description": "Frase de busca. Vazia = as mensagens mais recentes." },
                    "limit": { "type": "integer", "description": "Máximo de mensagens (1 a 15, padrão 6)." },
                    "last": { "type": "integer", "description": "Com `thread`: em vez de buscar, devolve as últimas N mensagens dessa thread (1 a 20), da mais recente para a mais antiga, com o texto completo. Use para ler a resposta mais nova." }
                },
                "required": ["query"]
            }
        },
        {
            "type": "function",
            "name": "send_to_thread",
            "description": "Envia uma mensagem/pergunta à thread indicada, para o agente dela responder. Envia e volta na hora: NÃO espere a resposta. Diga ao usuário que enviou; quando ele pedir, leia a resposta com search_messages (thread + last). Use só quando o usuário pedir para enviar.",
            "parameters": {
                "type": "object",
                "properties": {
                    "thread": { "type": "string", "description": "thread_id (ou prefixo) ou título, vindo de search_threads." },
                    "message": { "type": "string", "description": "O texto completo a enviar à thread, claro e autossuficiente." }
                },
                "required": ["thread", "message"]
            }
        },
        {
            "type": "function",
            "name": "message_context",
            "description": "Mostra o que se conversava em volta de uma mensagem: traz `before` mensagens anteriores e `after` posteriores ao message_id (pergunta e resposta de cada uma). Só leitura.",
            "parameters": {
                "type": "object",
                "properties": {
                    "thread": { "type": "string", "description": "thread_id (ou prefixo) ou título." },
                    "message_id": { "type": "string", "description": "message_id vindo de search_messages." },
                    "before": { "type": "integer", "description": "Quantas mensagens antes (0 a 10, padrão 4)." },
                    "after": { "type": "integer", "description": "Quantas mensagens depois (0 a 10, padrão 2)." },
                    "max_chars": { "type": "integer", "description": "Limite de caracteres por texto (200 a 6000, padrão 1500)." }
                },
                "required": ["thread", "message_id"]
            }
        }
    ])
}

/// Instruções da persona + orientação fixa sobre as ferramentas (threads).
pub fn instructions_with_tools(settings: &RealtimeSettings) -> String {
    format!(
        "{}\n\nVocê é uma voz de conversa sobre o conteúdo das threads do usuário: conversa com ele sobre o que está nas threads e, quando ele pedir, envia uma mensagem a uma thread. Ferramentas de leitura, em passos opcionais: 1) `search_threads` acha a thread pelo assunto; 2) `search_messages` acha as mensagens relevantes (numa thread ou, sem `thread`, em todas — se a busca na thread não satisfizer, expanda para todas); 3) `message_context` mostra o que se falava antes e depois de uma mensagem. Para ler o que o agente respondeu por último numa thread, use `search_messages` com `thread` e `last` (ex.: last=3 traz as 3 últimas, da mais recente para trás). `send_to_thread` envia uma mensagem à thread: só envie quando o usuário pedir, depois diga que enviou e siga a conversa sem esperar; quando ele avisar que o agente respondeu, leia com `last`. Comece pelo passo mais barato que resolva e só desça se precisar, para não gastar contexto. Use frases de busca curtas com as palavras-chave que o usuário falou. Ao falar de quando algo aconteceu, use o campo `time_ago` (\"há 3 dias\"), nunca a data em formato técnico. Fale de forma natural e curta sobre o que leu; se não achou, diga que não achou em vez de inventar.",
        settings.instructions.trim()
    )
}

fn turn_detection(settings: &RealtimeSettings) -> Value {
    if is_push_to_talk(settings) {
        return Value::Null;
    }
    let kind = settings.turn_detection.trim();
    if kind.eq_ignore_ascii_case("semantic_vad") {
        json!({ "type": "semantic_vad" })
    } else {
        json!({
            "type": "server_vad",
            "silence_duration_ms": 600,
            "threshold": settings.vad_threshold.clamp(0.0, 1.0),
            "interrupt_response": settings.barge_in
        })
    }
}

/// `session.update` no formato beta.
pub fn legacy_session_update(settings: &RealtimeSettings) -> Value {
    json!({
        "type": "session.update",
        "session": {
            "modalities": ["audio", "text"],
            "voice": settings.voice,
            "instructions": instructions_with_tools(settings),
            "input_audio_format": "pcm16",
            "output_audio_format": "pcm16",
            "input_audio_transcription": transcription(settings),
            "turn_detection": turn_detection(settings),
            "tools": tools_spec(),
            "tool_choice": "auto"
        }
    })
}

/// Transcrição do áudio do usuário: opcional. Campo vazio → `null` (o servidor
/// rejeitaria o `session.update` inteiro com `{"model": ""}`, e a sessão ficaria
/// sem persona e sem ferramentas).
fn transcription(settings: &RealtimeSettings) -> Value {
    let m = settings.transcription_model.trim();
    if m.is_empty() {
        Value::Null
    } else {
        json!({ "model": m })
    }
}

/// `session.update` no formato GA.
pub fn ga_session_update(settings: &RealtimeSettings) -> Value {
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "output_modalities": ["audio"],
            "instructions": instructions_with_tools(settings),
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "turn_detection": turn_detection(settings),
                    "transcription": transcription(settings)
                },
                "output": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "voice": settings.voice
                }
            },
            "tools": tools_spec(),
            "tool_choice": "auto"
        }
    })
}

pub fn session_update(variant: SessionVariant, settings: &RealtimeSettings) -> Value {
    match variant {
        SessionVariant::Legacy => legacy_session_update(settings),
        SessionVariant::Ga => ga_session_update(settings),
    }
}

pub fn audio_append(base64: &str) -> Value {
    json!({ "type": "input_audio_buffer.append", "audio": base64 })
}

pub fn audio_commit() -> Value {
    json!({ "type": "input_audio_buffer.commit" })
}

pub fn audio_clear() -> Value {
    json!({ "type": "input_audio_buffer.clear" })
}

pub fn response_create() -> Value {
    json!({ "type": "response.create" })
}

pub fn response_cancel() -> Value {
    json!({ "type": "response.cancel" })
}

pub fn function_call_output(call_id: &str, output: &Value) -> Value {
    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "function_call_output",
            "call_id": call_id,
            "output": output.to_string()
        }
    })
}

pub fn user_text_item(text: &str) -> Value {
    json!({
        "type": "conversation.item.create",
        "item": {
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": text }]
        }
    })
}

pub fn truncate_item(item_id: &str, audio_end_ms: u64) -> Value {
    json!({
        "type": "conversation.item.truncate",
        "item_id": item_id,
        "content_index": 0,
        "audio_end_ms": audio_end_ms
    })
}

/// O erro indica parâmetro desconhecido no `session.update` (variante errada)?
pub fn is_unknown_parameter_error(code: Option<&str>, message: &str, param: Option<&str>) -> bool {
    let m = message.to_ascii_lowercase();
    let code_hit = code.is_some_and(|c| {
        let c = c.to_ascii_lowercase();
        c == "unknown_parameter" || c == "invalid_request_error" && m.contains("unknown parameter")
    });
    code_hit
        || m.contains("unknown parameter")
        || m.contains("unknown_parameter")
        || m.contains("unrecognized request argument")
        || (m.contains("missing required parameter")
            && param.is_some_and(|p| p.starts_with("session.")))
        || param.is_some_and(|p| {
            p.starts_with("session.") && (m.contains("unknown") || m.contains("invalid"))
        })
}

/// Evento do servidor já classificado (ambas as nomenclaturas).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    SessionCreated,
    SessionUpdated,
    SpeechStarted,
    SpeechStopped,
    InputTranscript(String),
    ResponseCreated,
    AudioDelta {
        item_id: Option<String>,
        delta: String,
    },
    AudioDone,
    OutputTranscript(String),
    TextDone(String),
    FunctionCall {
        name: String,
        call_id: String,
        arguments: String,
    },
    ResponseDone {
        status: Option<String>,
        usage: Option<Value>,
    },
    Error {
        code: Option<String>,
        message: String,
        param: Option<String>,
    },
    RateLimits,
    Other(String),
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn parse_server_event(text: &str) -> Result<ServerEvent, serde_json::Error> {
    let v: Value = serde_json::from_str(text)?;
    Ok(classify(&v))
}

pub fn classify(v: &Value) -> ServerEvent {
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "session.created" => ServerEvent::SessionCreated,
        "session.updated" => ServerEvent::SessionUpdated,
        "input_audio_buffer.speech_started" => ServerEvent::SpeechStarted,
        "input_audio_buffer.speech_stopped" => ServerEvent::SpeechStopped,
        "conversation.item.input_audio_transcription.completed" => {
            ServerEvent::InputTranscript(str_field(v, "transcript").unwrap_or_default())
        }
        "response.created" => ServerEvent::ResponseCreated,
        "response.audio.delta" | "response.output_audio.delta" => ServerEvent::AudioDelta {
            item_id: str_field(v, "item_id"),
            delta: str_field(v, "delta").unwrap_or_default(),
        },
        "response.audio.done" | "response.output_audio.done" => ServerEvent::AudioDone,
        "response.audio_transcript.done" | "response.output_audio_transcript.done" => {
            ServerEvent::OutputTranscript(str_field(v, "transcript").unwrap_or_default())
        }
        "response.text.done" | "response.output_text.done" => {
            ServerEvent::TextDone(str_field(v, "text").unwrap_or_default())
        }
        "response.function_call_arguments.done" => ServerEvent::FunctionCall {
            name: str_field(v, "name").unwrap_or_default(),
            call_id: str_field(v, "call_id").unwrap_or_default(),
            arguments: match v.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            },
        },
        "response.done" => ServerEvent::ResponseDone {
            status: v.get("response").and_then(|r| str_field(r, "status")),
            usage: v.get("response").and_then(|r| r.get("usage")).cloned(),
        },
        "error" => {
            let err = v.get("error").cloned().unwrap_or(Value::Null);
            ServerEvent::Error {
                code: str_field(&err, "code"),
                message: str_field(&err, "message").unwrap_or_else(|| err.to_string()),
                param: str_field(&err, "param"),
            }
        }
        "rate_limits.updated" => ServerEvent::RateLimits,
        other => ServerEvent::Other(other.to_string()),
    }
}

/// Argumentos das ferramentas de busca/leitura da voz (campos ausentes → `None`).
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(default)]
pub struct ToolArgs {
    pub query: String,
    pub message: String,
    pub last: Option<usize>,
    pub thread: String,
    pub message_id: String,
    pub limit: Option<usize>,
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub max_chars: Option<usize>,
}

/// Faz o parse dos argumentos (string JSON) de uma ferramenta de leitura.
pub fn parse_tool_args(raw: &str) -> Result<ToolArgs, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("argumentos vazios".into());
    }
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("argumentos inválidos: {e}"))?;
    // Alguns modelos devolvem a string JSON duplamente codificada.
    let v = match v {
        Value::String(inner) => {
            serde_json::from_str(&inner).map_err(|e| format!("argumentos inválidos: {e}"))?
        }
        other => other,
    };
    serde_json::from_value(v).map_err(|e| format!("argumentos inválidos: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> RealtimeSettings {
        RealtimeSettings {
            voice: "verse".into(),
            transcription_model: "whisper-1".into(),
            ..Default::default()
        }
    }

    #[test]
    fn legacy_shape() {
        let v = legacy_session_update(&settings());
        assert_eq!(v["type"], "session.update");
        let s = &v["session"];
        assert_eq!(s["modalities"], json!(["audio", "text"]));
        assert_eq!(s["voice"], "verse");
        assert_eq!(s["input_audio_format"], "pcm16");
        assert_eq!(s["output_audio_format"], "pcm16");
        assert_eq!(s["input_audio_transcription"]["model"], "whisper-1");
        assert_eq!(s["turn_detection"]["type"], "server_vad");
        assert_eq!(s["turn_detection"]["silence_duration_ms"], 600);
        assert_eq!(s["tool_choice"], "auto");
        let names: Vec<&str> = s["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "search_threads",
                "search_messages",
                "send_to_thread",
                "message_context"
            ]
        );
        assert_eq!(
            s["tools"][2]["parameters"]["required"],
            json!(["thread", "message"])
        );
        assert_eq!(
            s["tools"][3]["parameters"]["required"],
            json!(["thread", "message_id"])
        );
        assert!(s.get("type").is_none());
    }

    #[test]
    fn ga_shape() {
        let v = ga_session_update(&settings());
        let s = &v["session"];
        assert_eq!(s["type"], "realtime");
        assert_eq!(
            s["audio"]["input"]["format"],
            json!({"type": "audio/pcm", "rate": 24000})
        );
        assert_eq!(s["audio"]["input"]["turn_detection"]["type"], "server_vad");
        assert_eq!(s["audio"]["input"]["transcription"]["model"], "whisper-1");
        assert_eq!(s["audio"]["output"]["voice"], "verse");
        assert_eq!(s["audio"]["output"]["format"]["rate"], 24000);
        assert!(s.get("modalities").is_none());
        assert!(s.get("input_audio_format").is_none());
        assert_eq!(s["tools"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn empty_transcription_model_is_omitted() {
        let mut st = settings();
        st.transcription_model = "  ".into();
        assert!(ga_session_update(&st)["session"]["audio"]["input"]["transcription"].is_null());
        assert!(legacy_session_update(&st)["session"]["input_audio_transcription"].is_null());
    }

    #[test]
    fn ptt_disables_turn_detection_and_semantic_vad_has_no_silence() {
        let mut st = settings();
        st.activation = "push_to_talk".into();
        assert!(legacy_session_update(&st)["session"]["turn_detection"].is_null());
        assert!(ga_session_update(&st)["session"]["audio"]["input"]["turn_detection"].is_null());
        st.activation = "toggle".into();
        st.turn_detection = "semantic_vad".into();
        let td = &legacy_session_update(&st)["session"]["turn_detection"];
        assert_eq!(td["type"], "semantic_vad");
        assert!(td.get("silence_duration_ms").is_none());
    }

    #[test]
    fn variant_preference() {
        assert_eq!(
            SessionVariant::preferred_for("gpt-realtime"),
            SessionVariant::Ga
        );
        assert_eq!(
            SessionVariant::preferred_for("gpt-realtime-mini"),
            SessionVariant::Ga
        );
        assert_eq!(
            SessionVariant::preferred_for("gpt-4o-realtime-preview"),
            SessionVariant::Legacy
        );
        assert_eq!(SessionVariant::Ga.other(), SessionVariant::Legacy);
    }

    #[test]
    fn parses_tool_args() {
        let a = parse_tool_args(r#"{"thread":"Vendas","query":"deploy","limit":5}"#).unwrap();
        assert_eq!(
            (a.thread.as_str(), a.query.as_str(), a.limit),
            ("Vendas", "deploy", Some(5))
        );
        let b = parse_tool_args(r#"{"message_id":"ab"}"#).unwrap();
        assert!(b.thread.is_empty() && b.before.is_none());
        // duplamente codificado
        assert_eq!(
            parse_tool_args(r#""{\"query\":\"x\"}""#).unwrap().query,
            "x"
        );
        assert!(parse_tool_args("").is_err());
        assert!(parse_tool_args("not json").is_err());
    }

    #[test]
    fn classifies_both_namings() {
        let legacy = json!({"type":"response.audio.delta","item_id":"it_1","delta":"AAAA"});
        let ga = json!({"type":"response.output_audio.delta","item_id":"it_2","delta":"BBBB"});
        assert_eq!(
            classify(&legacy),
            ServerEvent::AudioDelta {
                item_id: Some("it_1".into()),
                delta: "AAAA".into()
            }
        );
        assert_eq!(
            classify(&ga),
            ServerEvent::AudioDelta {
                item_id: Some("it_2".into()),
                delta: "BBBB".into()
            }
        );
        assert_eq!(
            classify(&json!({"type":"response.output_audio_transcript.done","transcript":"olá"})),
            ServerEvent::OutputTranscript("olá".into())
        );
        assert_eq!(
            classify(&json!({"type":"response.audio_transcript.done","transcript":"oi"})),
            ServerEvent::OutputTranscript("oi".into())
        );
        let fc = json!({"type":"response.function_call_arguments.done","name":"search_messages","call_id":"c1","arguments":"{\"thread\":\"p\"}"});
        assert_eq!(
            classify(&fc),
            ServerEvent::FunctionCall {
                name: "search_messages".into(),
                call_id: "c1".into(),
                arguments: "{\"thread\":\"p\"}".into()
            }
        );
        let err = json!({"type":"error","error":{"type":"invalid_request_error","code":"unknown_parameter","message":"Unknown parameter: 'session.audio'.","param":"session.audio"}});
        match classify(&err) {
            ServerEvent::Error {
                code,
                message,
                param,
            } => {
                assert!(is_unknown_parameter_error(
                    code.as_deref(),
                    &message,
                    param.as_deref()
                ));
            }
            other => panic!("{other:?}"),
        }
        assert!(!is_unknown_parameter_error(
            Some("rate_limit_exceeded"),
            "Too many requests",
            None
        ));
        assert_eq!(
            classify(&json!({"type":"weird.event"})),
            ServerEvent::Other("weird.event".into())
        );
    }

    #[test]
    fn outbound_shapes() {
        let out = function_call_output("c1", &json!({"status":"working","task_id":"t1"}));
        assert_eq!(out["item"]["type"], "function_call_output");
        assert_eq!(out["item"]["call_id"], "c1");
        let parsed: Value = serde_json::from_str(out["item"]["output"].as_str().unwrap()).unwrap();
        assert_eq!(parsed["status"], "working");
        let item = user_text_item("[Resultado]: ok");
        assert_eq!(item["item"]["role"], "user");
        assert_eq!(item["item"]["content"][0]["type"], "input_text");
        let tr = truncate_item("it", 1234);
        assert_eq!(tr["audio_end_ms"], 1234);
        assert_eq!(tr["content_index"], 0);
    }
}
