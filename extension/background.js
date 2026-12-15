// Tells Pact's program on this computer which websites are in use: the one in
// the tab in front, and those playing sound. Nothing is sent anywhere else.
// Pact answers with the tabs to close when a group's time is used up.

const PROGRAM = "app.pact.sites";
const HEARTBEAT_MS = 2000;
const RETRY_MS = 10000;

let port = null;
let sending = false;
let again = false;

function connect() {
  port = browser.runtime.connectNative(PROGRAM);
  port.onMessage.addListener((message) => {
    for (const tab of message.close ?? []) close(tab);
  });
  // Pact isn't installed, stopped, or was updated: try again later.
  port.onDisconnect.addListener(() => {
    port = null;
    setTimeout(connect, RETRY_MS);
  });
  send();
}

// The tab's number and host name, for web pages only.
function site(tab) {
  if (!tab?.url) return null;
  const url = new URL(tab.url);
  if (url.protocol !== "https:" && url.protocol !== "http:") return null;
  return { id: tab.id, host: url.hostname };
}

async function send() {
  if (!port) return;
  if (sending) {
    again = true;
    return;
  }
  sending = true;
  try {
    const windows = await browser.windows.getAll();
    // None when another program, or a private window this can't see, is in front.
    const front = windows.find((w) => w.focused);
    const [active] = front
      ? await browser.tabs.query({ active: true, windowId: front.id })
      : [];
    const audible = await browser.tabs.query({ audible: true });
    port?.postMessage({
      active: site(active),
      playing: audible.map(site).filter(Boolean),
    });
  } finally {
    sending = false;
    if (again) {
      again = false;
      send();
    }
  }
}

// Opens Pact's "limit reached" page in place of the site, unless the tab has
// moved on since.
async function close({ id, host, url }) {
  try {
    const tab = await browser.tabs.get(id);
    if (site(tab)?.host !== host) return;
    if (url) await browser.tabs.update(id, { url });
    else await browser.tabs.remove(id);
  } catch {
    // The tab is already gone.
  }
}

browser.tabs.onActivated.addListener(send);
browser.tabs.onRemoved.addListener(send);
browser.tabs.onUpdated.addListener(send, { properties: ["url", "audible"] });
browser.windows.onFocusChanged.addListener(send);
setInterval(send, HEARTBEAT_MS);
connect();
