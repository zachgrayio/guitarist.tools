use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(webkit_needs_dmabuf_workaround)");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && webkit_version().is_some_and(|version| version < (2, 54))
    {
        // WebKitGTK before 2.54 can spin the web process with its DMA-BUF
        // renderer on some Mesa/GBM stacks (reproduced with the Ubuntu 22.04
        // build on NixOS). The GLX fallback still uses the GPU.
        println!("cargo:rustc-cfg=webkit_needs_dmabuf_workaround");
    }

    tauri_build::build();
}

fn webkit_version() -> Option<(u32, u32)> {
    let output = Command::new("pkg-config")
        .args(["--modversion", "webkit2gtk-4.1"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let version = String::from_utf8(output.stdout).ok()?;
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}
