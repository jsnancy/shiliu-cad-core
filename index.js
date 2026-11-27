/**
 * shiliu-cad-core —— 十六 CAD 核心组件的加载器。
 *
 * 用法：
 *   import { mountCAD } from "shiliu-cad-core";
 *   const handle = await mountCAD(document.getElementById("cad"), {
 *     base: "/static/shiliu-cad/", // 可选，默认用包内 dist/
 *   });
 *
 * 组件本身是 NSGo 编译出的 WebAssembly 应用：`mount()` 会在宿主元素里建一个
 * canvas，并接管滚轮缩放、拖动平移、单击拾取、删除/撤销、主题切换与导出。
 */

/** 默认的 dist 目录（相对于本文件）。 */
function defaultBase() {
  return new URL("./dist/", import.meta.url).href;
}

/**
 * 把 CAD 预览挂到宿主元素上。
 *
 * @param {HTMLElement} el 宿主容器（需要有确定的宽高，组件按容器尺寸自适应）。
 * @param {{ base?: string, config?: object }} [options]
 *   base —— dist 目录的 URL（部署到 CDN 或子路径时用）。
 *   config —— 覆盖 nsgo.json 的字段（一般不需要）。
 * @returns {Promise<{ dispose?: () => void }>} 挂载结果，dispose 可卸载。
 */
export async function mountCAD(el, options = {}) {
  if (!el) throw new Error("shiliu-cad-core: 需要宿主元素");
  const base = options.base ?? defaultBase();
  const baseURL = new URL(base, document.baseURI);
  const configURL = new URL("nsgo.json", baseURL);

  const resp = await fetch(configURL.href);
  if (!resp.ok) {
    throw new Error(`shiliu-cad-core: 取不到 ${configURL.href}（HTTP ${resp.status}）`);
  }
  const config = { ...(await resp.json()), ...(options.config ?? {}) };

  const mod = await import(new URL(config.loader, baseURL).href);
  const mount = mod.mount ?? mod.default?.mount;
  if (typeof mount !== "function") {
    throw new Error("shiliu-cad-core: dist 里的 loader 没有导出 mount()");
  }
  return mount(el, baseURL.href, { config });
}

/** 只读探测：dist 是否就位（宿主页面做可用性检查时用）。 */
export async function probe(base = defaultBase()) {
  try {
    const resp = await fetch(new URL("nsgo.json", new URL(base, document.baseURI)).href);
    if (!resp.ok) return { ok: false, status: resp.status };
    const config = await resp.json();
    return { ok: true, version: config.version, wasm: config.wasm, wasmSize: config.wasmSize };
  } catch (e) {
    return { ok: false, error: e.message };
  }
}

export default { mountCAD, probe };
