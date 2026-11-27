// Written by nsgo: the page runs the app.
import { mount } from "./nsgo.7172b2de4c.js";
document.addEventListener("gesturestart", (e) => e.preventDefault());
mount(null, null, { config: {"version":"0.1.0","release":true,"wasm":"app.88085abfe6.wasm","wasmSize":27002670,"exec":"wasm_exec.0c949f4996.js","loader":"nsgo.7172b2de4c.js","resources":{"THIRD_PARTY_NOTICES.txt":"THIRD_PARTY_NOTICES.a985c91454.txt"}} }).catch((e) => {
  console.error(e);
  const message = document.createElement("pre");
  message.textContent = "The app could not be loaded: " + e.message;
  message.style.cssText = "margin:20px;white-space:pre-wrap;font:13px ui-monospace,monospace";
  document.body.append(message);
});
