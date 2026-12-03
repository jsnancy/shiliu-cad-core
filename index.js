/**
 * shiliu-cad-core —— 十六 CAD 核心组件的加载器（Rust/WASM 渲染核）。
 *
 * 用法：
 *   import { mountCAD } from "shiliu-cad-core";
 *   const handle = await mountCAD(document.getElementById("cad"), {
 *     base: "/static/shiliu-cad/", // 可选，默认用包内 dist/
 *   });
 *
 * 组件本身是 Rust 编译出的 WebAssembly（wgpu / WebGPU，WebGL2 兜底）：`mount()` 会在
 * 宿主元素里建一个 canvas，并在 module worker 里解析 DWG/DXF，主线程只负责上传与渲染。
 * 交互由组件接管：滚轮以光标为不动点缩放、拖动平移、双击 fit、触摸双指缩放。
 */

/** 默认的 dist 目录（相对于本文件）。 */
function defaultBase() {
  return new URL("./dist/", import.meta.url).href;
}

/**
 * 把 CAD 预览挂到宿主元素上。
 *
 * @param {HTMLElement} el 宿主容器（需要有确定的宽高，组件按容器尺寸自适应）。
 * @param {{ base?: string, config?: object, doc?: object }} [options]
 *   base —— dist 目录的 URL（部署到 CDN 或子路径时用）。
 *   config —— 覆盖 manifest.json 的字段（一般不需要）。
 *   doc —— 图纸来源（{ name, data }），不传时读 globalThis.__shiliuCadDWG。
 * @returns {Promise<{ dispose?: () => void }>} 挂载结果，dispose 可卸载。
 */
export async function mountCAD(el, options = {}) {
  if (!el) throw new Error("shiliu-cad-core: 需要宿主元素");
  const base = options.base ?? defaultBase();
  const { mount } = await import(new URL("mount.js", base).href);
  return mount(el, base, { config: options.config, doc: options.doc });
}

/**
 * 探测 dist 是否可加载，返回 manifest.json 的内容（组件清单）。
 *
 * @param {string} [base] dist 目录 URL。
 */
export async function probe(base = defaultBase()) {
  const res = await fetch(new URL("manifest.json", base), { cache: "no-cache" });
  if (!res.ok) throw new Error(`shiliu-cad-core: manifest.json ${res.status}`);
  return res.json();
}

export default { mountCAD, probe };
