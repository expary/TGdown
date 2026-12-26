//! Stream one big file through the existing account connection. A bounded
//! window overlaps network round trips without changing album send order.

use super::{account_error, PART_BYTES};
use crate::common::error::Result;
use crate::service::tg::transfer::ProgressHandle;
use futures::{stream, TryStreamExt};
use grammers_client::{media::Uploaded, Client};
use grammers_mtsender::InvocationError;
use grammers_tl_types::{functions::upload::SaveBigFilePart, types::InputFileBig};
use std::{future::Future, time::Instant};
use tokio::io::{AsyncRead, AsyncReadExt};

pub(super) async fn upload_big(
    client: &Client,
    reader: &mut (impl AsyncRead + Unpin),
    size: usize,
    name: String,
    progress: Option<ProgressHandle>,
    workers: usize,
) -> Result<Uploaded> {
    let started = Instant::now();
    let file = save_parts(reader, size, name, progress, workers, |part| async move {
        client.invoke(&part).await
    })
    .await?;
    let elapsed = started.elapsed();
    tracing::info!(
        chunk_concurrency = workers,
        parts = file.parts,
        uploaded_bytes = size,
        elapsed_ms = elapsed.as_millis() as u64,
        bytes_per_second = (size as f64 / elapsed.as_secs_f64().max(0.001)) as u64,
        "Telegram 已接收文件全部上传分块"
    );
    Ok(Uploaded::from_raw(file.into()))
}

async fn save_parts<F, Fut>(
    reader: &mut (impl AsyncRead + Unpin),
    size: usize,
    name: String,
    progress: Option<ProgressHandle>,
    workers: usize,
    save: F,
) -> Result<InputFileBig>
where
    F: Fn(SaveBigFilePart) -> Fut,
    Fut: Future<Output = std::result::Result<bool, InvocationError>>,
{
    let id = rand::random::<i64>();
    let part_size = PART_BYTES as usize;
    let parts = i32::try_from(size.div_ceil(part_size)).map_err(account_error)?;
    // Read in order from one open handle. The stream stops pulling when
    // the window is full. No detached workers can outlive an error or retry.
    let requests = stream::try_unfold((reader, 0), move |(reader, index)| async move {
        if index == parts {
            return Ok(None);
        }
        let len = (size - index as usize * part_size).min(part_size);
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).await.map_err(|e| {
            account_error(format!(
                "读取本地上传分块 {index} 失败，预期 {len} 字节。{e}"
            ))
        })?;
        let request = SaveBigFilePart {
            file_id: id,
            file_part: index,
            file_total_parts: parts,
            bytes,
        };
        Ok(Some((request, (reader, index + 1))))
    });
    requests
        .try_for_each_concurrent(workers.max(1), |part| {
            let index = part.file_part;
            let len = part.bytes.len();
            let response = save(part);
            let progress = progress.as_ref();
            async move {
                let stored = response.await.map_err(|e| {
                    account_error(format!("上传分块 {index} 失败，共 {parts} 块。{e}"))
                })?;
                if !stored {
                    return Err(account_error(format!(
                        "Telegram 拒收上传分块 {index}，共 {parts} 块"
                    )));
                }
                if let Some(progress) = progress {
                    progress.add(len as u64);
                }
                Ok(())
            }
        })
        .await?;
    Ok(InputFileBig {
        id,
        parts,
        name: if name.is_empty() { "a".into() } else { name },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::transfer::{progress, TransferDirection, TransferScope};
    use std::{cell::RefCell, future::ready};
    use tokio::sync::oneshot;

    const PART: usize = PART_BYTES as usize;

    #[test]
    fn only_big_file_parts_skip_outgoing_gzip() {
        use grammers_mtproto::{
            mtp::{Encrypted, Mtp},
            DequeBuffer,
        };
        use grammers_tl_types::{functions::upload::SaveFilePart, Serializable};

        fn packed_size(request: &[u8]) -> usize {
            let mut buffer = DequeBuffer::with_capacity(0, 0);
            let mut protocol = Encrypted::build().finish([0; 256]);
            assert!(protocol.push(&mut buffer, request).is_some());
            buffer.len()
        }
        // Use compressible data so this also catches a silently dropped Cargo patch.
        let big = SaveBigFilePart {
            file_id: 1,
            file_part: 0,
            file_total_parts: 22,
            bytes: vec![0; PART],
        }
        .to_bytes();
        let small = SaveFilePart {
            file_id: 2,
            file_part: 0,
            bytes: vec![0; PART],
        }
        .to_bytes();
        assert!(packed_size(&big) >= big.len());
        assert!(packed_size(&small) < small.len());
    }

    #[tokio::test]
    async fn window_is_bounded_and_only_acknowledged_bytes_advance_upload_progress() {
        let size = 20 * PART + 17;
        let mut data = vec![0; size + 1];
        for (i, part) in data.chunks_mut(PART).enumerate() {
            part.fill(i as u8);
        }
        let mut reader = data.as_slice();
        let scope = TransferScope::new(-1201, TransferDirection::Upload, Some(size as u64));
        scope.start();
        let requests = RefCell::new(Vec::new());
        let mut upload = Box::pin(save_parts(
            &mut reader,
            size,
            "clip.mp4".into(),
            Some(scope.handle()),
            8,
            |part| {
                let (tx, rx) = oneshot::channel();
                requests.borrow_mut().push((part, tx));
                async move { rx.await.unwrap() }
            },
        ));
        assert!(futures::poll!(&mut upload).is_pending());
        assert_eq!(requests.borrow().len(), 8);
        assert_eq!(progress(-1201).unwrap().transferred_bytes, 0);
        let id = requests.borrow()[0].0.file_id;
        let mut confirmed = 0;
        let mut order = Vec::new();
        // Always release the newest request first, keeping part 0 outstanding.
        for n in 0..21 {
            assert_eq!(requests.borrow().len(), (21 - n).min(8));
            let (part, reply) = requests.borrow_mut().pop().unwrap();
            assert_eq!(part.file_id, id);
            assert_eq!(part.file_total_parts, 21);
            let i = part.file_part as usize;
            order.push(i);
            assert_eq!(part.bytes, &data[i * PART..((i + 1) * PART).min(size)]);
            confirmed += part.bytes.len() as u64;
            reply.send(Ok(true)).unwrap();
            if n < 20 {
                assert!(futures::poll!(&mut upload).is_pending());
                assert_eq!(progress(-1201).unwrap().transferred_bytes, confirmed);
            }
        }
        let file = upload.await.unwrap();
        assert_eq!(file.id, id);
        assert_eq!(file.parts, 21);
        assert_eq!(file.name, "clip.mp4");
        assert_eq!(reader.len(), 1);
        order.sort_unstable();
        assert_eq!(order, (0..21).collect::<Vec<_>>());
        assert_eq!(progress(-1201).unwrap().transferred_bytes, size as u64);
    }

    #[tokio::test]
    async fn rejected_part_stops_queued_work_and_drops_other_waiters() {
        let size = 12 * PART;
        let mut reader = tokio::io::repeat(7).take(size as u64);
        let scope = TransferScope::new(-1202, TransferDirection::Upload, Some(size as u64));
        scope.start();
        let waiting = RefCell::new(Vec::new());
        let mut upload = Box::pin(save_parts(
            &mut reader,
            size,
            "test.bin".into(),
            Some(scope.handle()),
            4,
            |part| {
                let (tx, rx) = oneshot::channel();
                waiting.borrow_mut().push((part.file_part, tx));
                async move { rx.await.unwrap() }
            },
        ));
        assert!(futures::poll!(&mut upload).is_pending());
        assert_eq!(waiting.borrow().len(), 4);
        let (i, tx) = waiting.borrow_mut().remove(2);
        assert_eq!(i, 2);
        tx.send(Ok(false)).unwrap();
        assert!(upload
            .await
            .unwrap_err()
            .to_string()
            .contains("拒收上传分块 2"));
        assert!(waiting.borrow().iter().all(|(_, tx)| tx.is_closed()));
        assert_eq!(reader.limit(), (size - 4 * PART) as u64);
        assert_eq!(progress(-1202).unwrap().transferred_bytes, 0);
    }

    #[tokio::test]
    async fn short_local_tail_or_rpc_failure_cannot_produce_a_file_reference() {
        let data = vec![1; PART + 3];
        let mut reader = data.as_slice();
        let err = save_parts(&mut reader, PART + 4, String::new(), None, 1, |part| {
            assert_eq!(part.file_part, 0);
            ready(Ok(true))
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("读取本地上传分块 1"));
        let mut reader = data.as_slice();
        let error = save_parts(&mut reader, PART + 3, String::new(), None, 1, |part| {
            assert_eq!(part.file_part, 0);
            ready(Err(InvocationError::Rpc(
                grammers_tl_types::types::RpcError {
                    error_code: 420,
                    error_message: "FLOOD_WAIT_75".into(),
                }
                .into(),
            )))
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("FLOOD_WAIT"));
        assert_eq!(reader.len(), 3);
        let mut reader = data.as_slice();
        let file = save_parts(&mut reader, PART, String::new(), None, 1, |part| {
            assert_eq!(part.bytes.len(), PART);
            ready(Ok(true))
        })
        .await
        .unwrap();
        assert_eq!(file.parts, 1);
        assert_eq!(file.name, "a");
        assert_eq!(reader.len(), 3);
    }
}
