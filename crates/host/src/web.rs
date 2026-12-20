//! 內建網頁客戶端（與 iOS App 共用 repo 根目錄的 web/）

pub struct Asset {
    pub content_type: &'static str,
    pub body: &'static [u8],
}

pub fn get(path: &str) -> Option<Asset> {
    let (content_type, body): (&str, &[u8]) = match path {
        "/" | "/index.html" => ("text/html; charset=utf-8", include_bytes!("../../../web/index.html")),
        "/app.js" => ("text/javascript; charset=utf-8", include_bytes!("../../../web/app.js")),
        "/style.css" => ("text/css; charset=utf-8", include_bytes!("../../../web/style.css")),
        "/manifest.json" => ("application/manifest+json", include_bytes!("../../../web/manifest.json")),
        "/icon.svg" => ("image/svg+xml", include_bytes!("../../../web/icon.svg")),
        _ => return None,
    };
    Some(Asset { content_type, body })
}
