//! Reconcile a subscriber under its ordinary writer. Never retire or replace
//! a durable history until the new header and all original receipts are saved.
use super::*;
use crate::model::tg::args::atg_download_template::TgDownloadTemplate;
use crate::service::tg::stg_download::{registry::TaskWrite, template_sync};
use std::sync::Arc;

impl<S: SnapshotStore> Checkpoints<S> {
    pub(in crate::service::tg::stg_download) async fn sync_template(
        &self,
        id: i64,
    ) -> Result<bool> {
        let writer = lock_task(id).await?;
        let Some((template, archived)) = writer
            .update(|s| {
                if s.running || s.batch_in_progress() {
                    return Ok(None);
                }
                let Some(template) = s.pending_template.clone() else {
                    return Ok(None);
                };
                if template_sync::matches(&s.task, &template) {
                    s.pending_template = None;
                    s.template_error = None;
                    return Ok(None);
                }
                if s.receipt_index.is_err() {
                    s.pending_template = None;
                    s.template_error =
                        Some("模板未应用，已停止调度。请先核对原任务的发布回执".into());
                    return Ok(None);
                }
                Ok(Some((template, s.archived)))
            })
            .await?
        else {
            return Ok(false);
        };
        let result = self.apply_template(id, &writer, archived, &template).await;
        if let Err(error) = &result {
            writer
                .update(|s| {
                    if s.pending_template
                        .as_ref()
                        .is_some_and(|t| Arc::ptr_eq(t, &template))
                    {
                        s.template_error =
                            Some(format!("模板同步未完成，已停止调度并将自动重试。{error}"));
                    }
                    Ok(())
                })
                .await?;
        }
        result
    }

    async fn apply_template(
        &self,
        id: i64,
        writer: &TaskWrite,
        archived: Option<archive::Summary>,
        template: &Arc<TgDownloadTemplate>,
    ) -> Result<bool> {
        let mut candidate = match archived {
            Some(summary) => archive::verify(self.0.load(id).await?, summary).await?,
            None => writer.snapshot().await?,
        };
        if let Err(error) = template_sync::prepare(&mut candidate, template).await {
            // A task cannot infer missing task-level identities or targets.
            // Keep the prior binding and wait for a compatible template save.
            writer
                .update(|s| {
                    if s.pending_template
                        .as_ref()
                        .is_some_and(|t| Arc::ptr_eq(t, template))
                    {
                        s.pending_template = None;
                        s.template_error = Some(format!("模板未应用，已停止调度。{error}"));
                    }
                    Ok(())
                })
                .await?;
            return Ok(false);
        }
        // Existing hot indexes already contain the original receipt scopes.
        // Only rehydrate a cold archive when it really becomes runnable.
        let summary = archive::after_save(&candidate).await;
        let hydrated = if archived.is_some() && summary.is_none() {
            let snapshot = candidate.clone();
            Some(
                tokio::task::spawn_blocking(move || {
                    let state = DownloadTaskState::from_snapshot(snapshot);
                    state
                        .receipt_index
                        .as_ref()
                        .map_err(|reason| Error::Message(reason.clone()))?;
                    Ok::<_, Error>(state)
                })
                .await
                .map_err(|e| Error::Message(format!("模板切换索引恢复中断: {e}")))??,
            )
        } else {
            None
        };
        if let Err(error) = self.0.save(Write::Template, &candidate).await {
            // A commit reply can be lost. Require an exact read-back before
            // making that revision visible, including the complete history.
            let Ok(durable) = self.0.load(id).await else {
                return Err(error);
            };
            let candidate = candidate.clone();
            let confirmed = tokio::task::spawn_blocking(move || -> Result<bool> {
                Ok(durable.fingerprint()? == candidate.fingerprint()?)
            })
            .await
            .map_err(|e| Error::Message(format!("模板同步核对中断: {e}")))??;
            if !confirmed {
                return Err(error);
            }
        }
        let (ready, retired) = writer
            .update(|s| {
                if let Some(loaded) = hydrated {
                    s.hydrate(loaded);
                }
                let old_task = std::mem::replace(&mut s.task, candidate.task);
                s.last_scanned_message_id = candidate.last_scanned_message_id;
                s.record_version = Default::default();
                let cache = std::mem::take(&mut s.resources);
                if s.pending_template
                    .as_ref()
                    .is_some_and(|t| Arc::ptr_eq(t, template))
                {
                    s.pending_template = None;
                    s.template_error = None;
                }
                let cold = summary.map(|a| s.archive(a));
                Ok((state::can_start(s), (old_task, cache, cold)))
            })
            .await?;
        drop(retired);
        Ok(ready)
    }
}
