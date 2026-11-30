//! 把 Windows 图标与版本信息写入可执行文件，使资源管理器显示「象」图标。

fn main() {
    println!("cargo:rerun-if-changed=../../assets/xiangqi.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/xiangqi.ico");
    res.set("ProductName", "中国象棋");
    res.set("FileDescription", "中国象棋");
    res.set("OriginalFilename", "中国象棋.exe");
    if let Ok(version) = std::env::var("CARGO_PKG_VERSION") {
        res.set("ProductVersion", &version);
        res.set("FileVersion", &version);
    }
    if let Err(err) = res.compile() {
        println!("cargo:warning=嵌入 Windows 图标失败：{err}");
    }
}
