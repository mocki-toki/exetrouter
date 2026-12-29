//! One meter per inference attempt. HTTP body consumption may outlive usage
//! finalization, so enqueue the snapshot when the last consumer lets go.
use crate::{store::Database, Result};
use serde_json::{json, Value};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};

#[derive(Default)]
pub(crate) struct Counts {
    pub client_in: usize,
    pub client_encoded: usize,
    pub client_out: usize,
    pub upstream_out: usize,
    pub upstream_in: usize,
    pub http_encoded: Option<usize>,
    pub reused: Option<bool>,
    pub deflate: bool,
    pub mode: &'static str,
    pub reason: &'static str,
    pub retry: bool,
    tcp_out: usize,
    tcp_in: usize,
}

struct Exchange {
    db: Database,
    application: &'static str,
    session: Option<String>,
    id: Option<String>,
    counts: Counts,
}

impl Exchange {
    fn flush(&mut self) {
        let Some(id) = self.id.take() else { return };
        let c = std::mem::take(&mut self.counts);
        let application = self.application;
        let session = self.session.clone();
        self.db.enqueue_traffic(move |conn| {
            let compression = if c.deflate {"deflate"} else if c.http_encoded.is_some_and(|n| n < c.upstream_out) {"zstd"} else {"identity"};
            let result = conn.execute("INSERT INTO inference_traffic
              (usage_id,application,mode,reason,retry,reused,compression,client_in,client_encoded,client_out,upstream_out,upstream_in,http_encoded,ws_tcp_out,ws_tcp_in,session_group)
              SELECT id,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16 FROM usage_events WHERE request_id=?1",
                rusqlite::params![id,application,c.mode,c.reason,c.retry,c.reused,compression,c.client_in,c.client_encoded,c.client_out,c.upstream_out,c.upstream_in,c.http_encoded,c.reused.map(|_|c.tcp_out),c.reused.map(|_|c.tcp_in),session]);
            if !matches!(result, Ok(1)) {tracing::warn!(event="traffic_snapshot_failed");}
        });
    }
}
impl Drop for Exchange {
    fn drop(&mut self) {
        self.flush();
    }
}

#[derive(Clone)]
pub(crate) struct Meter(Arc<Mutex<Exchange>>);
tokio::task_local! {pub(crate) static ACTIVE: Meter;}
impl Meter {
    pub fn new(db: Database, application: &'static str, session: Option<String>) -> Self {
        Self(Arc::new(Mutex::new(Exchange {
            db,
            application,
            session,
            id: None,
            counts: Counts::default(),
        })))
    }
    pub fn update(&self, f: impl FnOnce(&mut Counts)) {
        if let Ok(mut e) = self.0.lock() {
            f(&mut e.counts)
        }
    }
    pub fn start(&self, id: &str, mode: &'static str, reason: &'static str, retry: bool) {
        if let Ok(mut e) = self.0.lock() {
            e.flush();
            e.id = Some(id.to_owned());
            e.counts.mode = mode;
            e.counts.reason = reason;
            e.counts.retry = retry;
        }
    }
}
pub(crate) fn count(f: impl FnOnce(&mut Counts)) {
    // The HTTP scope also covers account selection and the WS handshake.
    // Only the client body is attributable before submission starts.
    let _ = ACTIVE.try_with(|m| {
        if let Ok(mut e) = m.0.lock() {
            if e.id.is_some() {
                f(&mut e.counts);
            }
        }
    });
}
// Account selection may read OAuth and catalog JSON between two submissions.
// Only inference response readers should contribute to the current attempt.
pub(crate) async fn inference_json(response: reqwest::Response, limit: usize) -> Result<Value> {
    let bytes =
        crate::oauth::read_bounded_with(response, limit, |len| count(|c| c.upstream_in += len))
            .await?;
    serde_json::from_slice(&bytes).map_err(|_| "invalid upstream JSON".into())
}

pub(crate) fn body_len(request: &reqwest::Request) -> usize {
    request
        .body()
        .and_then(reqwest::Body::as_bytes)
        .map_or(0, <[u8]>::len)
}

// Below tungstenite and TLS. Only count I/O polled during an active turn;
// connection establishment and idle control traffic have no attempt owner.
pub struct Socket(pub(crate) TcpStream);
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = result {
            count(|c| c.tcp_in += buf.filled().len() - before);
        }
        result
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = result {
            count(|c| c.tcp_out += n);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

pub fn report(
    conn: &rusqlite::Connection,
    user: Option<i64>,
    since: &str,
    by: &str,
) -> Result<Value> {
    let seconds = match since {
        "1h" => 3600,
        "24h" => 86400,
        "7d" => 604800,
        "30d" => 2592000,
        _ => return Err("invalid traffic window".into()),
    };
    let group = match by {
        "user" => "e.user_id",
        "token" => "e.token_id",
        "account" => "e.account_id",
        "model" => "e.model",
        "session" => "t.session_group",
        "transport" => "e.client_transport || ' → ' || e.upstream_transport",
        "mode" => "t.mode",
        "reason" => "t.reason",
        "application" => "t.application",
        "compression" => "t.compression",
        "status" => "e.status",
        _ => return Err("invalid traffic grouping".into()),
    };
    let end = chrono::Utc::now().timestamp() + 1;
    let start = end - seconds;
    // Keep the user/time index usable for remote reports.
    let scope = if user.is_some() {
        "e.user_id=?3"
    } else {
        "?3 IS NULL"
    };
    let mut statement=conn.prepare(&format!("SELECT coalesce(cast({group} AS TEXT),'unknown') AS label,
        count(*) AS attempts, count(t.usage_id) AS measured,
        sum(client_in) AS client_in, sum(client_encoded) AS client_encoded, sum(client_out) AS client_out,
        sum(upstream_out) AS upstream_out, sum(upstream_in) AS upstream_in,
        sum(http_encoded) AS http_encoded, sum(ws_tcp_out) AS ws_tcp_out, sum(ws_tcp_in) AS ws_tcp_in,
        sum(retry) AS retries, sum(reused) AS reused, count(reused) AS sockets,
        sum(CASE WHEN retry THEN upstream_out ELSE upstream_out*0 END) AS retry_payload,
        sum(CASE WHEN e.status!='completed' THEN upstream_out ELSE upstream_out*0 END) AS failed_payload,
        sum(client_out+coalesce(http_encoded,ws_tcp_out,0)) AS estimated_out,
        sum(mode='delta') AS deltas, sum(mode='replay') AS replays,
        sum(CASE WHEN t.usage_id IS NOT NULL THEN input_tokens END) AS input_tokens,
        sum(CASE WHEN t.usage_id IS NOT NULL THEN output_tokens END) AS output_tokens
        FROM usage_events e LEFT JOIN inference_traffic t ON t.usage_id=e.id
        WHERE e.at_utc>=?1 AND e.at_utc<?2 AND {scope}
        AND e.client_transport IN ('websocket','http_sse','http_json','http') AND e.request_id IS NOT NULL
        GROUP BY 1 ORDER BY estimated_out DESC,1 LIMIT 501"))?;
    let mut rows = statement
        .query_map(rusqlite::params![start, end, user], |row| {
            let mut item = json!({"group":row.get::<_,String>(0)?});
            for i in 1..row.as_ref().column_count() {
                item[row.as_ref().column_name(i)?] = json!(row.get::<_, Option<i64>>(i)?);
            }
            let ratio=|a:&str,b:&str|item[a].as_f64().zip(item[b].as_f64()).filter(|(_,b)|*b>0.).map(|(a,b)|a/b);
            let efficiency=json!({
                "outbound_mb_per_million_input_tokens":ratio("estimated_out","input_tokens"),
                "client_bytes_per_output_token":ratio("client_out","output_tokens"),
                "delta_fraction":ratio("deltas","measured"),
                "replay_fraction":ratio("replays","measured"),
                "socket_reuse_fraction":ratio("reused","sockets"),
                "upstream_payload_to_transport_ratio":item["upstream_out"].as_f64().and_then(|n|{
                    let sent=item["ws_tcp_out"].as_f64().unwrap_or_default()+item["http_encoded"].as_f64().unwrap_or_default();
                    (sent>0.).then_some(n/sent)
                })
            });
            item["efficiency"]=efficiency;
            Ok(item)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = rows.len() > 500;
    rows.truncate(500);
    Ok(
        json!({"since":since,"from_utc":start,"to_utc":end,"by":by,"truncated":truncated,"rows":rows}),
    )
}

pub fn render(v: &Value) -> String {
    use std::fmt::Write;
    let mut text = format!(
        "Inference traffic · {} by {} · bytes\n",
        v["since"].as_str().unwrap_or_default(),
        v["by"].as_str().unwrap_or_default()
    );
    for r in v["rows"].as_array().into_iter().flatten() {
        let n = |key: &str| {
            r[key]
                .as_i64()
                .map_or_else(|| "—".to_string(), |n| n.to_string())
        };
        let _ = writeln!(
            text,
            "{}  measured {}/{}  outbound estimate {}",
            r["group"].as_str().unwrap_or_default(),
            n("measured"),
            n("attempts"),
            n("estimated_out")
        );
        let _ = writeln!(
            text,
            "  From client {} (encoded {})  to client {}",
            n("client_in"),
            n("client_encoded"),
            n("client_out")
        );
        let _ = writeln!(
            text,
            "  From upstream {}  to upstream {} (HTTP encoded {}, WS TCP {})",
            n("upstream_in"),
            n("upstream_out"),
            n("http_encoded"),
            n("ws_tcp_out")
        );
        let _ = writeln!(
            text,
            "  Deltas {}  replays {}  retries {} ({} bytes)  WS reused {}/{}",
            n("deltas"),
            n("replays"),
            n("retries"),
            n("retry_payload"),
            n("reused"),
            n("sockets")
        );
    }
    if v["truncated"] == true {
        text.push_str("Showing the first 500 groups.\n");
    }
    text.push_str("Directions from router. Payload counts are not billable network totals.\n");
    text
}
