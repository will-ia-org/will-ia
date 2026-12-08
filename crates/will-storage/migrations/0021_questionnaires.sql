-- Questionários do agente (ferramenta ask_user): bloco de perguntas na conversa
-- da thread; a resposta do usuário volta como mensagem normal.
CREATE TABLE IF NOT EXISTS questionnaires (
  id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL,
  spec TEXT NOT NULL,
  answered_at TEXT,
  answers TEXT,
  answered_by TEXT
);
CREATE INDEX IF NOT EXISTS questionnaires_thread ON questionnaires(thread_id, created_at);
