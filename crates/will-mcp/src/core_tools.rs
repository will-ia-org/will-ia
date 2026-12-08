//! Ferramentas do próprio serviço: notify_user, list_threads, create_thread, send_to_thread, ask_user, kb_info.

use async_trait::async_trait;
use std::path::PathBuf;
use std::sync::Arc;
use will_core::tools::{arg_opt_bool, arg_opt_str, arg_str};
use will_core::{
    Event, EventBus, Module, Origin, SharedThreadHost, ThreadId, ToolContext, ToolError,
    ToolOutput, ToolPolicy, ToolProvider, ToolSpec, WillTool,
};

pub struct CoreTools {
    pub host: SharedThreadHost,
    pub bus: EventBus,
    pub kb_path: PathBuf,
    pub mcp_url: Arc<parking_lot::RwLock<String>>,
    pub enable_thread_tools: bool,
}

impl ToolProvider for CoreTools {
    fn family(&self) -> &'static str {
        "core"
    }
    fn tools(&self) -> Vec<Arc<dyn WillTool>> {
        let mut v: Vec<Arc<dyn WillTool>> = vec![
            Arc::new(NotifyUser {
                bus: self.bus.clone(),
            }),
            Arc::new(KbInfo {
                kb_path: self.kb_path.clone(),
                mcp_url: self.mcp_url.clone(),
            }),
            Arc::new(ListThreads {
                host: self.host.clone(),
            }),
            Arc::new(CreateThread {
                host: self.host.clone(),
            }),
            Arc::new(SendToThread {
                host: self.host.clone(),
            }),
            Arc::new(AskUser {
                host: self.host.clone(),
            }),
        ];
        if !self.enable_thread_tools {
            v.truncate(2);
        }
        v
    }
    fn available(&self) -> bool {
        true
    }
}

fn schema(props: serde_json::Value, required: &[&str]) -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": props, "required": required})
}

struct NotifyUser {
    bus: EventBus,
}
#[async_trait]
impl WillTool for NotifyUser {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "notify_user".into(),
            description: "Mostra uma notificação nativa no desktop do usuário (título + corpo curto). Use para avisar que uma tarefa longa terminou.".into(),
            input_schema: schema(serde_json::json!({"title": {"type": "string"}, "body": {"type": "string"}}), &["title", "body"]),
            requires: vec![],
            default_policy: ToolPolicy::Auto,
            family: "core".into(),
        }
    }
    async fn call(
        &self,
        _ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let title = arg_str(&args, "title")?.to_string();
        let body = arg_str(&args, "body")?.to_string();
        tracing::info!(thread_id = ?_ctx.thread_id, title_chars = title.chars().count(), body_chars = body.chars().count(), "notify_user: notificação emitida");
        self.bus.emit(Event::Notification { title, body });
        Ok(ToolOutput::text("ok"))
    }
}

struct KbInfo {
    kb_path: PathBuf,
    mcp_url: Arc<parking_lot::RwLock<String>>,
}
#[async_trait]
impl WillTool for KbInfo {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "kb_info".into(),
            description: "Informações da base de conhecimento: caminho, URL do MCP local e catálogo de ferramentas em tools/README.md.".into(),
            input_schema: schema(serde_json::json!({}), &[]),
            requires: vec![],
            default_policy: ToolPolicy::Auto,
            family: "core".into(),
        }
    }
    async fn call(
        &self,
        ctx: ToolContext,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let readme = std::fs::read_to_string(self.kb_path.join("tools/README.md")).ok();
        Ok(ToolOutput::json(&serde_json::json!({
            "kb_path": self.kb_path,
            "mcp_url": *self.mcp_url.read(),
            "thread_id": ctx.thread_id,
            "origin": ctx.origin,
            "tools_readme": readme.map(|r| will_core::tools::truncate(&r, 8000)),
        })))
    }
}

struct ListThreads {
    host: SharedThreadHost,
}
#[async_trait]
impl WillTool for ListThreads {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_threads".into(),
            description:
                "Lista as threads (conversas) ativas do serviço com id, origem, título e estado."
                    .into(),
            input_schema: schema(serde_json::json!({}), &[]),
            requires: vec![Module::Engine],
            default_policy: ToolPolicy::Auto,
            family: "core".into(),
        }
    }
    async fn call(
        &self,
        _ctx: ToolContext,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let t = self.host.list_threads().await.map_err(ToolError::Failed)?;
        Ok(ToolOutput::json(&t))
    }
}

struct CreateThread {
    host: SharedThreadHost,
}
#[async_trait]
impl WillTool for CreateThread {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "create_thread".into(),
            description: "Cria uma nova thread (conversa paralela com o cérebro) e opcionalmente envia um prompt inicial. Útil para delegar trabalho longo. Com o espelho do Telegram ligado, a thread também vira um tópico no fórum (título = nome do tópico).".into(),
            input_schema: schema(serde_json::json!({"title": {"type": "string"}, "initial_prompt": {"type": "string"}}), &["title"]),
            requires: vec![Module::Engine],
            default_policy: ToolPolicy::Confirm,
            family: "core".into(),
        }
    }
    fn approval_summary(&self, args: &serde_json::Value) -> String {
        format!(
            "Criar thread '{}'",
            arg_opt_str(args, "title").unwrap_or("sem título")
        )
    }
    async fn call(
        &self,
        _ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let title = arg_str(&args, "title")?;
        let t = self
            .host
            .ensure_thread(&Origin::Ui, Some(title))
            .await
            .map_err(|e| {
                tracing::warn!(from_thread = ?_ctx.thread_id, error = %e, "create_thread falhou");
                ToolError::Failed(e)
            })?;
        let mut turn = None;
        if let Some(p) = arg_opt_str(&args, "initial_prompt") {
            turn = Some(
                self.host
                    .send_message(t.id, p)
                    .await
                    .map_err(|e| {
                        tracing::warn!(from_thread = ?_ctx.thread_id, thread_id = %t.id, error = %e, "create_thread: prompt inicial não enviado");
                        ToolError::Failed(e)
                    })?,
            );
        }
        tracing::info!(from_thread = ?_ctx.thread_id, thread_id = %t.id, turn_id = ?turn, "create_thread: thread criada pelo agente");
        Ok(ToolOutput::json(
            &serde_json::json!({"thread_id": t.id, "turn_id": turn}),
        ))
    }
}

struct SendToThread {
    host: SharedThreadHost,
}
#[async_trait]
impl WillTool for SendToThread {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "send_to_thread".into(),
            description: "Envia uma mensagem a outra thread existente (entra imediatamente, mesmo se ela estiver trabalhando).".into(),
            input_schema: schema(serde_json::json!({"thread_id": {"type": "string"}, "text": {"type": "string"}, "wait": {"type": "boolean", "description": "ignorado nesta versão"}}), &["thread_id", "text"]),
            requires: vec![Module::Engine],
            default_policy: ToolPolicy::Confirm,
            family: "core".into(),
        }
    }
    async fn call(
        &self,
        _ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let id = arg_str(&args, "thread_id")?;
        let tid =
            ThreadId::parse(id).map_err(|_| ToolError::InvalidArgs("thread_id inválido".into()))?;
        let text = arg_str(&args, "text")?;
        let _ = arg_opt_bool(&args, "wait");
        let turn = self
            .host
            .send_message(tid, text)
            .await
            .map_err(|e| {
                tracing::warn!(from_thread = ?_ctx.thread_id, thread_id = %tid, error = %e, "send_to_thread falhou");
                ToolError::Failed(e)
            })?;
        tracing::info!(from_thread = ?_ctx.thread_id, thread_id = %tid, turn_id = %turn, chars = text.chars().count(), "send_to_thread: mensagem entregue a outra thread");
        Ok(ToolOutput::json(&serde_json::json!({"turn_id": turn})))
    }
}

struct AskUser {
    host: SharedThreadHost,
}
#[async_trait]
impl WillTool for AskUser {
    fn spec(&self) -> ToolSpec {
        let option = serde_json::json!({
            "type": "object",
            "properties": {
                "label": {"type": "string", "description": "Texto curto da opção."},
                "hint": {"type": "string", "description": "OBRIGATÓRIA. Explica o que a opção significa e como seria na prática (1-3 frases), para o usuário decidir com contexto."}
            },
            "required": ["label", "hint"]
        });
        let question = serde_json::json!({
            "type": "object",
            "properties": {
                "section": {"type": "string", "description": "Opcional. Título do grupo: perguntas SEGUIDAS com o mesmo valor ficam agrupadas sob esse título na tela e na resposta (ex.: \"Entrega e recorte\")."},
                "text": {"type": "string", "description": "A pergunta."},
                "hint": {"type": "string", "description": "OBRIGATÓRIA. Explica melhor a pergunta: do que se trata, por que você precisa saber e o que muda conforme a resposta (1-3 frases)."},
                "kind": {"type": "string", "enum": ["single", "multiple"], "description": "single = uma opção; multiple = várias."},
                "options": {"type": "array", "items": option, "description": "Até 8 alternativas. NÃO inclua \"Outro\": a tela já oferece um campo de texto livre em toda pergunta."}
            },
            "required": ["text", "hint", "kind", "options"]
        });
        ToolSpec {
            name: "ask_user".into(),
            description: "Faz um questionário ao usuário na conversa desta thread (até 8 perguntas de escolha única ou múltipla, cada uma com dica; toda pergunta também aceita \"Outro\" em texto livre). Use quando precisar de decisões do usuário para prosseguir. NÃO espera: a ferramenta devolve na hora; ENCERRE o turno e aguarde — as respostas chegam como a próxima mensagem do usuário. A thread é a que está chamando. ATENÇÃO: o questionário só aparece no APP (ou na página web), NÃO no Telegram nem no WhatsApp: se o usuário estiver conversando por esses canais, NÃO use esta ferramenta — faça as perguntas em texto numerado na própria conversa.".into(),
            input_schema: schema(serde_json::json!({
                "title": {"type": "string", "description": "Título curto do questionário (opcional)."},
                "questions": {"type": "array", "items": question, "description": "1 a 8 perguntas."},
                "thread_id": {"type": "string", "description": "Opcional: só se a thread não for detectada automaticamente."}
            }), &["questions"]),
            requires: vec![Module::Engine],
            default_policy: ToolPolicy::Auto,
            family: "core".into(),
        }
    }
    async fn call(
        &self,
        ctx: ToolContext,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let tid = match (ctx.thread_id, arg_opt_str(&args, "thread_id")) {
            (Some(t), _) => t,
            (None, Some(id)) => ThreadId::parse(id)
                .map_err(|_| ToolError::InvalidArgs("thread_id inválido".into()))?,
            (None, None) => {
                return Err(ToolError::InvalidArgs(
                    "não consegui identificar a thread: passe thread_id".into(),
                ))
            }
        };
        let spec = will_core::questionnaire::parse_spec(&args).map_err(ToolError::InvalidArgs)?;
        let n = spec.questions.len();
        let id = self
            .host
            .create_questionnaire(tid, &spec)
            .await
            .map_err(|e| {
                tracing::warn!(thread_id = %tid, error = %e, "ask_user falhou");
                ToolError::Failed(e)
            })?;
        tracing::info!(thread_id = %tid, questionnaire_id = %id, questions = n, "ask_user: questionário publicado na thread");
        Ok(ToolOutput::json(&serde_json::json!({
            "questionnaire_id": id,
            "questions": n,
            "next": "Questionário publicado na conversa. Encerre seu turno agora e aguarde: as respostas chegarão como a próxima mensagem do usuário."
        })))
    }
}
