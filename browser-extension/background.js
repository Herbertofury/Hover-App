const HOST = "com.hover.preview";
// Match the native host's one-MiB inbound JSON frame limit.
const MAX_MESSAGE_BYTES = 1024 * 1024;
const httpUrl = (raw) => {
  if (typeof raw !== "string" || !raw || raw.length > MAX_MESSAGE_BYTES) return null;
  if (!/^https?:\/\//i.test(raw) || raw !== raw.trim() || /[\u0000-\u001f\u007f]/.test(raw)) return null;
  try {
    const url = new URL(raw);
    if (!["http:", "https:"].includes(url.protocol) || !url.hostname ||
        url.username || url.password) return null;
    return url;
  } catch {
    return null;
  }
};

chrome.runtime.onMessage.addListener((message, sender) => {
  // This bridge is for our injected web content script, not arbitrary extension pages.
  if (sender?.id !== chrome.runtime.id || !sender.tab || !httpUrl(sender.url)) return;
  if (!message || typeof message !== "object") return;

  let payload;
  if (message.type === "exit") {
    payload = { type: "exit" };
  } else if (message.type === "hover" && httpUrl(message.url)) {
    // Preserve the exact supported URL, including its query/fragment. Never
    // relay unrelated properties from an untrusted content-script payload.
    payload = { type: "hover", url: message.url };
  } else {
    return;
  }

  if (new TextEncoder().encode(JSON.stringify(payload)).length > MAX_MESSAGE_BYTES) return;

  // One-shot native messaging keeps the host alive for its request/response.
  // A missing host or the current host exiting without a reply is expected
  // during development; consume lastError without logging private URLs.
  try {
    chrome.runtime.sendNativeMessage(HOST, payload, () => {
      void chrome.runtime.lastError;
    });
  } catch {
    // No retry or false delivery acknowledgement when the host is unavailable.
  }
});
