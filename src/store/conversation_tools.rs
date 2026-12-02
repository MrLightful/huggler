use super::*;
use serde_json::{Value, json};

impl Database {
    pub(crate) fn conversation_tool_target(
        &self,
        token: &str,
        target: Option<&ThreadId>,
    ) -> Result<(ThreadId, RunId)> {
        let (caller, run, project) = self.caller(token)?;
        let Some(target) = target.filter(|target| **target != caller) else {
            return Ok((caller, run));
        };
        self.db
            .query_row(
                "SELECT 1 FROM thread t WHERE t.id=?1 AND (t.project=?2 OR EXISTS (
                    SELECT 1 FROM agent_workspace_launch l
                    JOIN receipt r ON r.command_id=l.command_id
                    WHERE l.caller_thread=?3 AND l.thread_id=t.id AND l.follow_revoked=0
                 ))
                 AND NOT EXISTS (
                    SELECT 1 FROM delegated_task d WHERE d.child_thread=t.id
                    AND d.request_key IS NOT NULL AND d.parent_thread!=?3
                 )",
                params![target.0, project.0, caller.0],
                |_| Ok(()),
            )
            .optional()?
            .ok_or(Error::Forbidden)?;
        Ok((target.clone(), run))
    }

    pub(crate) fn latest_conversation_run(&self, thread: &ThreadId) -> Result<Option<Run>> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT {RUN_FIELDS} FROM run WHERE thread_id=? ORDER BY coalesce(delivery_slot,ordinal) DESC LIMIT 1"
                ),
                [&thread.0],
                run_row,
            )
            .optional()?)
    }

    pub(crate) fn conversation_run_needs_input(&self, run: &RunId) -> Result<bool> {
        Ok(self.db.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM permission WHERE run_id=?1 AND expired=0 AND decision IS NULL)
                 OR EXISTS(SELECT 1 FROM user_question WHERE run_id=?1 AND state IN ('pending','answering'))",
        )?.query_row([&run.0], |row| row.get(0))?)
    }

    /// Include a run on the page containing its latest message so older pages
    /// cannot repeat the same activity.
    pub(crate) fn conversation_page_activity(
        &self,
        thread: &ThreadId,
        messages: &[crate::HistoryItem],
    ) -> Result<Vec<crate::RunActivity>> {
        let mut latest = self
            .db
            .prepare_cached("SELECT id FROM message WHERE run_id=? ORDER BY rowid DESC LIMIT 1")?;
        let mut runs = Vec::new();
        for item in messages {
            let message = &item.message;
            let latest_id: String = latest.query_row([&message.run_id.0], |row| row.get(0))?;
            if latest_id == message.id.0 {
                runs.push(&message.run_id);
            }
        }
        let mut activity = self.activity(thread, &runs)?;
        for run in &mut activity {
            run.items.reverse();
        }
        Ok(activity)
    }

    pub(crate) fn search_conversations(
        &self,
        token: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let (_, _, project) = self.caller(token)?;
        let needle = query.to_ascii_lowercase();
        let mut statement = self.db.prepare_cached(
            "WITH candidates AS MATERIALIZED (
                SELECT t.id,t.name,o.title_revision,o.position,history_contains(t.name,?2) AS title_match
                FROM thread t JOIN thread_order o USING(id)
                WHERE t.project=?1 AND NOT EXISTS (
                    SELECT 1 FROM delegated_task d WHERE d.child_thread=t.id
                    AND d.request_key IS NOT NULL
                )
             )
             SELECT c.id,c.name,m.id,m.role,coalesce(m.attachment_caption,m.text)
             FROM candidates c LEFT JOIN message m ON m.rowid=(
                SELECT msg.rowid FROM run r JOIN message msg ON msg.run_id=r.id
                WHERE c.title_match=0 AND r.thread_id=c.id AND history_contains(coalesce(msg.attachment_caption,msg.text),?2)
                ORDER BY msg.rowid DESC LIMIT 1
             )
             WHERE c.title_match OR m.id IS NOT NULL
             ORDER BY c.title_match DESC,
                CASE WHEN c.title_match THEN c.title_revision ELSE m.rowid END DESC,
                CASE WHEN c.title_match AND c.title_revision=0 THEN c.position END DESC, c.id
             LIMIT ?3",
        )?;
        Ok(statement
            .query_map(params![project.0, needle, limit as i64], |row| {
                let id = ThreadId(row.get(0)?);
                let title: String = row.get(1)?;
                let Some(message_id) = row.get::<_, Option<String>>(2)? else {
                    return Ok(json!({"threadId": id, "title": title, "source": "title"}));
                };
                let message_id = MessageId(message_id);
                let role: String = row.get(3)?;
                let text: String = row.get(4)?;
                let offset = history::literal_match_offset(text.as_bytes(), needle.as_bytes())
                    .unwrap_or_default();
                let start = text.floor_char_boundary(offset.saturating_sub(80));
                let end = text.floor_char_boundary((start + 512).min(text.len()));
                Ok(json!({
                    "threadId": id, "title": title, "source": role,
                    "messageId": message_id, "snippet": &text[start..end],
                }))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn rename_conversation(
        &mut self,
        token: &str,
        target: Option<&ThreadId>,
        title: &str,
        expected_revision: i64,
        key: &str,
    ) -> Result<(crate::ThreadTitle, bool)> {
        let (caller, _, _) = self.caller(token)?;
        let child = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM delegated_task WHERE child_thread=? AND request_key IS NOT NULL)",
            [&caller.0],
            |row| row.get::<_, bool>(0),
        )?;
        if target.is_some_and(|target| *target != caller) || child {
            return Err(Error::Forbidden);
        }
        if !crate::conversation_title::is_valid_title(title)
            || key.trim().is_empty()
            || key.len() > 256
        {
            return Err(Error::Invalid(
                "expected a valid title and clientRequestId".into(),
            ));
        }
        let tx = self.db.transaction()?;
        let receipt = tx
            .query_row(
                "SELECT title,expected_revision,resulting_revision FROM thread_rename_receipt
             WHERE thread_id=? AND request_key=?",
                params![caller.0, key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((name, expected, revision)) = receipt {
            if name != title || expected != expected_revision {
                return Err(Error::RenameConflict(
                    "clientRequestId already used for a different rename".into(),
                ));
            }
            return Ok((
                crate::ThreadTitle {
                    thread: caller,
                    name,
                    revision,
                },
                false,
            ));
        }
        let mut current = thread_title(&tx, &caller)?;
        if current.revision != expected_revision {
            return Err(Error::RenameConflict(
                "title has changed; read its current revision before retrying".into(),
            ));
        }
        let changed = current.name != title;
        if changed {
            update_thread_title(&tx, &caller, title)?;
            current = thread_title(&tx, &caller)?;
        }
        tx.execute(
            "INSERT INTO thread_rename_receipt VALUES(?,?,?,?,?)",
            params![caller.0, key, expected_revision, title, current.revision],
        )?;
        tx.commit()?;
        Ok((current, changed))
    }
}
