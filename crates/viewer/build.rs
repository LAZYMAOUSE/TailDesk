//! 把 TailDesk 圖示與檔案資訊寫進 exe

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    // GNU 工具鏈只用來做型別檢查，不一定有資源編譯器
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    winresource::WindowsResource::new()
        .set_icon("../../assets/icon.ico")
        .set("ProductName", "TailDesk")
        .set("FileDescription", "TailDesk Viewer")
        .compile()
        .expect("無法寫入 exe 圖示");
}
