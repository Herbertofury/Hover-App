const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { test } = require("node:test");
const source = fs.readFileSync("browser-extension/background.js", "utf8");

function fixture() {
  let listener;
  let unavailable = false;
  let lastErrorReads = 0;
  const legacy = [], native = [];
  const runtime = {
    id: "hover-fixture",
    onMessage: { addListener(fn) { listener = fn; } },
    connectNative(host) {
      const record = { host, disconnected: false };
      legacy.push(record);
      return {
        postMessage(value) { record.payload = JSON.parse(JSON.stringify(value)); },
        disconnect() { record.disconnected = true; },
      };
    },
    sendNativeMessage(host, payload, reply) {
      if (unavailable) throw Error("fixture host unavailable");
      native.push({ host, payload: JSON.parse(JSON.stringify(payload)), reply });
    },
    get lastError() { lastErrorReads++; return { message: "fixture host closed" }; },
  };
  vm.runInNewContext(source, { chrome: { runtime }, URL, TextEncoder });
  assert.equal(typeof listener, "function");
  const sender = { id: runtime.id, tab: { id: 1 }, url: "https://example.test/page" };
  return { send(message, from=sender) { return listener(message, from); }, sender, native, legacy,
    disable() { unavailable = true; }, get lastErrorReads() { return lastErrorReads; } };
}

test("one-shot native delivery preserves only supported hover and exit fields", () => {
  const f = fixture();
  const url = "https://example.test/image.png?quality=full#part";
  f.send({ type: "hover", url, unrelated: "discard" });
  f.send({ type: "hover", url: "http://example.test/image%20space.png" });
  f.send({ type: "exit", unrelated: "discard" });
  assert.equal(f.legacy.length, 0, "do not disconnect a native port before its response");
  assert.deepEqual(f.native.map(({ host, payload }) => ({ host, payload })), [
    { host: "com.hover.preview", payload: { type: "hover", url } },
    { host: "com.hover.preview", payload: { type: "hover", url: "http://example.test/image%20space.png" } },
    { host: "com.hover.preview", payload: { type: "exit" } },
  ]);
  f.native.forEach(record => record.reply());
  assert.equal(f.lastErrorReads, 3);
});

test("invalid and unsupported URLs cannot start a native process", () => {
  const f = fixture();
  for (const url of [undefined, 1, "", "file:///fixture.png", "data:image/png,test",
      "blob:https://example.test/fixture", "https://", "https:example.test/image", "https://user@example.test/image",
      "https://example.test/image\n.png", "https://example.test/" + "a".repeat(1024 * 1024 - 8)]) {
    f.send({ type: "hover", url });
  }
  f.send(null);
  f.send({ type: "unknown" });
  assert.equal(f.legacy.length + f.native.length, 0);
});

test("non-content-script senders are ignored and unavailable hosts do not throw", () => {
  const f = fixture();
  for (const sender of [{ ...f.sender, id: "other" }, { ...f.sender, tab: undefined },
      { ...f.sender, url: "chrome-extension://hover-fixture/page" }]) f.send({ type: "exit" }, sender);
  assert.equal(f.legacy.length + f.native.length, 0);
  f.disable();
  assert.doesNotThrow(() => f.send({ type: "hover", url: "http://example.test/image.png" }));
  assert.equal(f.native.length, 0);
});
