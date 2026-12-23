//! Repositório dos questionários do agente (`questionnaires`).

use crate::{fmt, now, parse_dt, Result, Storage, StorageError};
use sqlx::Row;
use will_core::questionnaire::{Answer, Questionnaire, QuestionnaireSpec};
use will_core::ThreadId;

fn row_to(r: &sqlx::sqlite::SqliteRow) -> Result<Questionnaire> {
    let thread_id: String = r.get("thread_id");
    let spec: String = r.get("spec");
    let answers: Option<String> = r.get("answers");
    let answered_at: Option<String> = r.get("answered_at");
    Ok(Questionnaire {
        id: r.get("id"),
        thread_id: thread_id
            .parse()
            .map_err(|_| StorageError::Secret("thread_id inválido".into()))?,
        created_at: parse_dt(&r.get::<String, _>("created_at")),
        spec: serde_json::from_str(&spec)?,
        answered_at: answered_at.as_deref().map(parse_dt),
        answers: answers.as_deref().map(serde_json::from_str).transpose()?,
        answered_by: r.get("answered_by"),
    })
}

impl Storage {
    pub async fn insert_questionnaire(
        &self,
        thread: ThreadId,
        spec: &QuestionnaireSpec,
    ) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO questionnaires (id, thread_id, created_at, spec) VALUES (?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(thread.to_string())
        .bind(fmt(now()))
        .bind(serde_json::to_string(spec)?)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn get_questionnaire(&self, id: &str) -> Result<Questionnaire> {
        let r = sqlx::query("SELECT * FROM questionnaires WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or(StorageError::NotFound)?;
        row_to(&r)
    }

    /// Do mais antigo para o mais novo.
    pub async fn list_questionnaires(&self, thread: ThreadId) -> Result<Vec<Questionnaire>> {
        let rows = sqlx::query(
            "SELECT * FROM questionnaires WHERE thread_id = ? ORDER BY created_at, rowid",
        )
        .bind(thread.to_string())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to).collect()
    }

    /// Grava a resposta só se ainda não houver (`false` = já respondido).
    pub async fn answer_questionnaire(
        &self,
        id: &str,
        answers: &[Answer],
        by: &str,
    ) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE questionnaires SET answered_at = ?, answers = ?, answered_by = ? \
             WHERE id = ? AND answered_at IS NULL",
        )
        .bind(fmt(now()))
        .bind(serde_json::to_string(answers)?)
        .bind(by)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Desfaz a resposta (o envio da mensagem falhou: o usuário tenta de novo).
    pub async fn reopen_questionnaire(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE questionnaires SET answered_at = NULL, answers = NULL, answered_by = NULL \
             WHERE id = ?",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use will_core::questionnaire::parse_spec;

    #[tokio::test]
    async fn questionnaire_lifecycle() {
        let st = Storage::open_memory().await.unwrap();
        let t = st
            .create_thread(&will_core::Origin::Ui, Some("t"))
            .await
            .unwrap();
        let spec = parse_spec(&serde_json::json!({
            "questions": [{
                "text": "Qual?", "hint": "Escolha o caminho a seguir.", "kind": "single",
                "options": [{"label": "A", "hint": "Primeira alternativa possível."}]
            }]
        }))
        .unwrap();
        let id = st.insert_questionnaire(t.id, &spec).await.unwrap();
        let list = st.list_questionnaires(t.id).await.unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].answered_at.is_none());
        let ans = vec![Answer {
            selected: vec![0],
            other: None,
        }];
        assert!(st.answer_questionnaire(&id, &ans, "will").await.unwrap());
        // segunda resposta não vale
        assert!(!st.answer_questionnaire(&id, &ans, "will").await.unwrap());
        let q = st.get_questionnaire(&id).await.unwrap();
        assert_eq!(q.answers.unwrap()[0].selected, vec![0]);
        st.reopen_questionnaire(&id).await.unwrap();
        assert!(st
            .get_questionnaire(&id)
            .await
            .unwrap()
            .answered_at
            .is_none());
    }
}
