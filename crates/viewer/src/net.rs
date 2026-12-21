//! 網路執行緒：WebSocket 收發 + JPEG 解碼，結果透過 channel 交給 UI。

use eframe::egui::{self, ColorImage};
use futures_util::{SinkExt, StreamExt};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use taildesk_proto::{normalize_addr, parse_frame, ClientMsg, HostMsg};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

pub enum NetEvent {
    Connected { name: String, w: u32, h: u32 },
    Size { w: u32, h: u32 },
    Monitors { count: usize, current: i32 },
    Frame { cursor: (i32, i32), rects: Vec<([usize; 2], ColorImage)> },
    AuthFail(String),
    Disconnected(String),
}

pub struct Conn {
    pub tx: mpsc::UnboundedSender<ClientMsg>,
    pub rx: std_mpsc::Receiver<NetEvent>,
}

impl Conn {
    pub fn send(&self, m: ClientMsg) {
        let _ = self.tx.send(m);
    }
}

pub fn spawn(addr: String, password: String, ctx: egui::Context) -> Conn {
    let (tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, rx) = std_mpsc::channel();
    std::thread::Builder::new()
        .name("net".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let r = rt.block_on(run(addr, password, ev_tx.clone(), cmd_rx, ctx.clone()));
            let msg = match r {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
            let _ = ev_tx.send(NetEvent::Disconnected(msg));
            ctx.request_repaint();
        })
        .expect("無法建立網路執行緒");
    Conn { tx, rx }
}

async fn run(
    addr: String,
    password: String,
    ev: std_mpsc::Sender<NetEvent>,
    mut cmds: mpsc::UnboundedReceiver<ClientMsg>,
    ctx: egui::Context,
) -> anyhow::Result<()> {
    let url = format!("ws://{}/ws", normalize_addr(&addr));
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(url.as_str()))
        .await
        .map_err(|_| anyhow::anyhow!("連線逾時"))??;
    if let Ok(s) = ws.get_ref().get_ref_tcp() {
        let _ = s.set_nodelay(true);
    }
    let (mut sink, mut stream) = ws.split();
    let to_msg = |m: &ClientMsg| Message::text(serde_json::to_string(m).unwrap());
    sink.send(to_msg(&ClientMsg::Auth { password })).await?;
    let mut name = String::new();

    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(c) => sink.send(to_msg(&c)).await?,
                None => {
                    let _ = sink.close().await;
                    return Ok(());
                }
            },
            msg = stream.next() => {
                let Some(msg) = msg else { anyhow::bail!("連線已關閉") };
                match msg? {
                    Message::Text(t) => match serde_json::from_str::<HostMsg>(t.as_str()) {
                        Ok(HostMsg::Hello { name: n, .. }) => name = n,
                        Ok(HostMsg::AuthOk { w, h }) => { let _ = ev.send(NetEvent::Connected { name: name.clone(), w, h }); }
                        Ok(HostMsg::AuthFail { msg }) => {
                            let _ = ev.send(NetEvent::AuthFail(msg));
                            ctx.request_repaint();
                            return Ok(());
                        }
                        Ok(HostMsg::Size { w, h }) => { let _ = ev.send(NetEvent::Size { w, h }); }
                        Ok(HostMsg::Monitors { list, current }) => { let _ = ev.send(NetEvent::Monitors { count: list.len(), current }); }
                        Ok(HostMsg::Cursor { .. }) => {}
                        Ok(HostMsg::Error { msg }) => eprintln!("host: {msg}"),
                        Err(_) => {}
                    },
                    Message::Binary(b) => {
                        if let Some(f) = parse_frame(&b) {
                            let mut rects = Vec::with_capacity(f.rects.len());
                            for (r, data) in f.rects {
                                match decode_jpeg(data) {
                                    Ok(img) => rects.push(([r.x as usize, r.y as usize], img)),
                                    Err(e) => eprintln!("JPEG 解碼失敗：{e}"),
                                }
                            }
                            // ack 由 UI 收下畫面後才送（見 poll_net）
                            let _ = ev.send(NetEvent::Frame { cursor: (f.cursor_x, f.cursor_y), rects });
                        } else {
                            sink.send(to_msg(&ClientMsg::Ack)).await?;
                        }
                    }
                    Message::Close(_) => anyhow::bail!("主機已關閉連線"),
                    _ => {}
                }
                ctx.request_repaint();
            }
        }
    }
}

fn decode_jpeg(data: &[u8]) -> anyhow::Result<ColorImage> {
    let mut dec = jpeg_decoder::Decoder::new(data);
    let pixels = dec.decode()?;
    let info = dec.info().ok_or_else(|| anyhow::anyhow!("缺少影像資訊"))?;
    let size = [info.width as usize, info.height as usize];
    Ok(match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => ColorImage::from_rgb(size, &pixels),
        jpeg_decoder::PixelFormat::L8 => {
            let rgb: Vec<u8> = pixels.iter().flat_map(|&v| [v, v, v]).collect();
            ColorImage::from_rgb(size, &rgb)
        }
        other => anyhow::bail!("不支援的像素格式 {other:?}"),
    })
}

/// 讓 `get_ref_tcp` 在不同的 MaybeTlsStream 版本下都能用
trait TcpRef {
    fn get_ref_tcp(&self) -> Result<&tokio::net::TcpStream, ()>;
}

impl TcpRef for tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream> {
    fn get_ref_tcp(&self) -> Result<&tokio::net::TcpStream, ()> {
        match self {
            tokio_tungstenite::MaybeTlsStream::Plain(s) => Ok(s),
            #[allow(unreachable_patterns)]
            _ => Err(()),
        }
    }
}
