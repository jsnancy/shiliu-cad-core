//! cads-web：把 cads-gpu 的段渲染内核搬进浏览器（wasm + wgpu）。
//!
//! 真实实现只在 wasm32 下编译（`src/wasm.rs`），因为 wgpu 的
//! `SurfaceTarget::Canvas` 与 wasm-bindgen 导出都只对 wasm 目标有意义。这样在宿主上
//! `cargo build --release`（workspace 全量）仍然通过，native 依赖不被拖进 web 侧。

#[cfg(target_arch = "wasm32")]
mod iconv;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(target_arch = "wasm32")]
pub use wasm::*;

/// 宿主目标的占位：让 cads-web 在非 wasm 目标下也能编译（rlib/cdylib 为空壳）。
#[cfg(not(target_arch = "wasm32"))]
pub fn desktop_placeholder() -> &'static str {
    "cads-web 只在 wasm32-unknown-unknown 下有实现"
}
