const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const state = { connected: false, port: null, hello: null, config: null, status: null, live: [] };

// ---------------------------------------------------------------- helpers

function toast(msg, bad = false) {
  const t = $('toast');
  t.textContent = msg;
  t.className = 'toast show' + (bad ? ' bad' : '');
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => (t.className = 'toast'), 3200);
}

function esc(s) {
  return String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
}

async function cmd(command) {
  try {
    await invoke('send_command', { command });
  } catch (e) {
    toast(String(e), true);
  }
}

function bars(rssi) {
  const n = rssi > -55 ? 4 : rssi > -67 ? 3 : rssi > -78 ? 2 : 1;
  return `<span class="bars">${[4, 7, 10, 14].map((h, i) => `<i style="height:${h}px" class="${i < n ? 'on' : ''}"></i>`).join('')}</span>`;
}

function ago(ms) {
  if (ms == null) return 'never';
  const s = Math.round(ms / 1000);
  return s < 60 ? `${s}s ago` : `${Math.round(s / 60)}m ago`;
}

function list(text) {
  return text.split(/[\s,]+/).map((x) => x.trim().toLowerCase()).filter(Boolean);
}

// ---------------------------------------------------------------- navigation

document.querySelectorAll('nav button').forEach((b) =>
  b.addEventListener('click', () => {
    document.querySelectorAll('nav button').forEach((x) => x.classList.toggle('active', x === b));
    document.querySelectorAll('section.view').forEach((v) => v.classList.toggle('active', v.id === 'view-' + b.dataset.view));
    $('title').textContent = b.textContent.trim();
  }),
);

// ---------------------------------------------------------------- connection

async function refreshPorts() {
  const ports = await invoke('list_ports');
  const settings = await invoke('get_settings');
  const sel = $('port');
  sel.innerHTML = ports.length
    ? ports.map((p) => `<option value="${esc(p.name)}">${esc(p.name)}  ${esc(p.description)}${p.likely_esp32 ? '' : ' (probably not an ESP32)'}</option>`).join('')
    : '<option value="">No USB serial ports found</option>';
  if (settings.last_port && ports.some((p) => p.name === settings.last_port)) sel.value = settings.last_port;
}

function setConnected(on) {
  state.connected = on;
  $('connectBtn').textContent = on ? 'Disconnect' : 'Connect';
  if (!on) {
    state.hello = state.status = null;
    renderStatus();
  }
  renderPill();
}

function renderPill() {
  const p = $('connPill');
  if (!state.connected) {
    p.className = 'pill';
    p.textContent = 'Not connected';
    return;
  }
  const w = state.status?.wifi?.state;
  const u = state.status?.uplink;
  if (u?.configured && u.enabled && u.last_http_code >= 200 && u.last_http_code < 300) {
    p.className = 'pill ok';
    p.textContent = 'Posting';
  } else if (w === 'connected') {
    p.className = 'pill ok';
    p.textContent = 'Connected, on Wi-Fi';
  } else {
    p.className = 'pill warn';
    p.textContent = w === 'connecting' ? 'Connected, joining Wi-Fi' : 'Connected over USB';
  }
}

$('refreshPorts').addEventListener('click', refreshPorts);
$('connectBtn').addEventListener('click', async () => {
  if (state.connected) {
    await invoke('disconnect');
    setConnected(false);
    return;
  }
  const port = $('port').value;
  if (!port) return toast('Pick a serial port first', true);
  try {
    await invoke('connect', { port });
    state.port = port;
    setConnected(true);
  } catch (e) {
    toast(String(e), true);
  }
});

// ---------------------------------------------------------------- device messages

listen('device', ({ payload: m }) => {
  switch (m.type) {
    case 'hello':
      state.hello = m;
      renderStatus();
      break;
    case 'config':
      state.config = m;
      renderConfig();
      break;
    case 'status':
      state.status = m;
      renderStatus();
      renderPill();
      break;
    case 'wifi_scan':
      renderScan(m.networks);
      break;
    case 'ack':
      if (m.ok) toast('Saved on the dongle');
      else toast(`The dongle said no: ${m.error}`, true);
      break;
  }
});

listen('device-closed', () => {
  if (state.connected) toast('The dongle disconnected', true);
  setConnected(false);
});

function stat(k, v, small = false) {
  return `<div class="stat"><div class="k">${esc(k)}</div><div class="v${small ? ' small' : ''}">${v}</div></div>`;
}

function renderStatus() {
  const h = state.hello;
  const s = state.status;
  if (!h && !s) {
    $('deviceHint').textContent = "Connect a dongle to see what it's doing.";
    $('stats').innerHTML = '';
    return;
  }
  $('deviceHint').textContent = h ? `Gateway ${h.id}, firmware ${h.fw} on ${h.chip}.` : '';
  if (!s) return;
  const w = s.wifi || {};
  const u = s.uplink || {};
  const wifiText = { connected: `${esc(w.ssid)} ${bars(w.rssi)}`, connecting: 'Joining…', not_configured: 'Not set up' }[w.state] || esc(w.state);
  let uplinkText = 'Not set up';
  if (u.configured && !u.enabled) uplinkText = 'Switched off';
  else if (u.configured) uplinkText = esc(postState(u, 'Waiting'));
  $('stats').innerHTML = [
    stat('Wi-Fi', wifiText, true),
    stat('IP address', esc(w.ip || 'none'), true),
    stat('Last post', uplinkText, true),
    stat('Posted', `${u.sightings_sent ?? 0} <span class="muted" style="font-size:12px">in ${u.batches_sent ?? 0} posts</span>`),
    stat('Failed posts', u.failures ?? 0),
    stat('Rejected', u.rejected ?? 0),
    stat('Waiting to send', s.pending ?? 0),
    stat('Dropped', (s.dropped_queue ?? 0) + (s.dropped_full ?? 0)),
    stat('Free memory', `${Math.round((s.heap_free ?? 0) / 1024)} KB`),
    stat('Up for', `${Math.round((s.uptime_ms ?? 0) / 60000)} min`),
    stat('Clock', s.time_synced ? 'Set' : 'Not set', true),
  ].join('');
}

// ---------------------------------------------------------------- config views

function renderConfig() {
  const c = state.config;
  if (!c) return;
  $('savedNets').innerHTML = c.wifi.length
    ? c.wifi
        .map(
          (n) => `<div class="item"><div class="grow"><div>${esc(n.ssid)}</div><div class="meta">${n.has_password ? 'Password saved' : 'Open network'}</div></div>
          <button class="btn danger" data-remove="${esc(n.ssid)}">Remove</button></div>`,
        )
        .join('')
    : '<div class="empty">No networks yet. Add one below.</div>';
  $('savedNets').querySelectorAll('[data-remove]').forEach((b) => b.addEventListener('click', () => cmd({ cmd: 'remove_wifi', ssid: b.dataset.remove })));

  $('url').value = c.uplink.url;
  $('apiKey').value = '';
  $('apiKey').placeholder = c.uplink.has_api_key ? 'Saved (leave blank to keep it)' : 'Not set';
  $('interval').value = c.uplink.interval_s;
  $('uplinkEnabled').checked = c.uplink.enabled;

  const f = c.filter;
  $('minRssi').value = Math.max(-110, f.min_rssi);
  $('minRssiVal').textContent = $('minRssi').value;
  $('companies').value = f.company_ids.join(', ');
  $('services').value = f.service_uuids.join(', ');
  $('prefixes').value = f.mac_prefixes.join(', ');
}

function renderScan(networks) {
  $('scanMsg').textContent = `${networks.length} networks found`;
  const seen = new Set();
  const unique = networks.sort((a, b) => b.rssi - a.rssi).filter((n) => !seen.has(n.ssid) && seen.add(n.ssid));
  $('scanList').innerHTML = unique
    .map(
      (n) => `<div class="item ${n.enterprise ? '' : 'clickable'}" data-ssid="${esc(n.ssid)}" data-ent="${n.enterprise}">
        ${bars(n.rssi)}<div class="grow"><div>${esc(n.ssid)}</div>
        <div class="meta">${n.enterprise ? 'WPA2-Enterprise, not supported' : n.secure ? 'Needs a password' : 'Open'} · channel ${n.channel} · ${n.rssi} dBm</div></div></div>`,
    )
    .join('');
  $('scanList').querySelectorAll('.item.clickable').forEach((el) =>
    el.addEventListener('click', () => {
      $('ssid').value = el.dataset.ssid;
      $('wifiPass').focus();
    }),
  );
}

$('scanWifi').addEventListener('click', () => {
  if (!state.connected) return toast('Connect the dongle first', true);
  $('scanMsg').textContent = 'Scanning, this takes a few seconds…';
  cmd({ cmd: 'scan_wifi' });
});

$('addNet').addEventListener('click', () => {
  const ssid = $('ssid').value.trim();
  if (!ssid) return toast('Type or pick a network name', true);
  cmd({ cmd: 'add_wifi', ssid, password: $('wifiPass').value });
  $('wifiPass').value = '';
});

$('saveUplink').addEventListener('click', () => {
  const url = $('url').value.trim();
  if (url && !/^https?:\/\//.test(url)) return toast('The URL must start with http:// or https://', true);
  if (url.startsWith('http://')) toast('Plain http sends your API key and data unencrypted');
  const c = { cmd: 'set_uplink', url, interval_s: Number($('interval').value) || 10, enabled: $('uplinkEnabled').checked };
  if ($('apiKey').value) c.api_key = $('apiKey').value;
  cmd(c);
});
$('uploadNow').addEventListener('click', () => cmd({ cmd: 'upload_now' }));

$('minRssi').addEventListener('input', () => ($('minRssiVal').textContent = $('minRssi').value));
$('saveFilter').addEventListener('click', () =>
  cmd({
    cmd: 'set_filter',
    min_rssi: Number($('minRssi').value),
    company_ids: list($('companies').value),
    service_uuids: list($('services').value),
    mac_prefixes: list($('prefixes').value),
  }),
);
$('presetAll').addEventListener('click', () => {
  $('companies').value = $('services').value = $('prefixes').value = '';
  $('minRssi').value = -110;
  $('minRssiVal').textContent = '-110';
});
$('presetBeacons').addEventListener('click', () => {
  $('companies').value = '004c, 0639, 0499';
  $('services').value = 'feaa, ffe1';
  $('prefixes').value = '';
});

// ---------------------------------------------------------------- forwarding

async function loadForwarding() {
  const s = await invoke('get_settings');
  const f = s.forwarding;
  $('fwdUrl').value = f.url;
  $('fwdKey').value = f.api_key;
  $('fwdInterval').value = f.interval_s || 10;
  $('fwdEnabled').checked = f.enabled;
}

$('saveFwd').addEventListener('click', async () => {
  const url = $('fwdUrl').value.trim();
  if (url && !/^https?:\/\//.test(url)) return toast('The URL must start with http:// or https://', true);
  await invoke('set_forwarding', {
    forwarding: { enabled: $('fwdEnabled').checked, url, api_key: $('fwdKey').value, interval_s: Number($('fwdInterval').value) || 10 },
  });
  toast('Saved');
});

// The last post's result, and when the next try is if it failed. Used for the dongle and the forwarder.
function postState(u, idle) {
  const inS = u.next_post_ms ? `${Math.ceil(u.next_post_ms / 1000)} s` : 'a moment';
  if (u.state === 'refused') return `${u.last_error}: check the URL and key. Trying again in ${inS}`;
  if (u.state === 'retrying') return `${u.last_error}, trying again in ${inS}`;
  if (u.last_http_code) return `HTTP ${u.last_http_code}, ${ago(u.last_ok_ago_ms)}`;
  return idle;
}

listen('forward-status', ({ payload: s }) => {
  if (!s.enabled) return ($('fwdStatus').textContent = 'Off');
  const last = postState(s, 'Waiting for the first post');
  $('fwdStatus').textContent = `${last} · ${s.sightings_sent} posted · ${s.pending} waiting`;
});

// ---------------------------------------------------------------- live

listen('live', ({ payload }) => {
  state.live = payload;
  renderLive();
});
$('liveSearch').addEventListener('input', renderLive);

function renderLive() {
  const q = $('liveSearch').value.trim().toLowerCase();
  const rows = state.live.filter((d) => !q || `${d.mac} ${d.kind} ${d.name ?? ''} ${d.raw}`.toLowerCase().includes(q));
  $('liveCount').textContent = `${state.live.length} devices${q ? `, ${rows.length} match` : ''}`;
  $('liveBody').innerHTML = rows.length
    ? rows
        .slice(0, 300)
        .map(
          (d) => `<tr><td class="mono">${esc(d.mac)}<div class="meta muted">${d.addr_type}</div></td>
          <td>${esc(d.kind)}${d.name ? `<div class="muted">${esc(d.name)}</div>` : ''}</td>
          <td>${bars(d.rssi)} ${d.rssi}</td><td>${d.count}</td><td>${ago(d.age_ms)}</td>
          <td class="mono raw">${esc(d.raw)}</td></tr>`,
        )
        .join('')
    : '<tr><td colspan="6" class="empty">Nothing heard yet. Connect a dongle and check the filters.</td></tr>';
}

// ---------------------------------------------------------------- firmware

$('flashBtn').addEventListener('click', async () => {
  const port = $('port').value;
  if (!port) return toast('Pick the dongle’s serial port first', true);
  $('flashBtn').disabled = true;
  $('flashMsg').textContent = 'Starting…';
  try {
    await invoke('flash_firmware', { port });
    setConnected(false);
  } catch (e) {
    $('flashBtn').disabled = false;
    $('flashMsg').textContent = '';
    toast(String(e), true);
  }
});

listen('flash-progress', async ({ payload: p }) => {
  const pct = p.total ? Math.round((100 * p.current) / p.total) : 0;
  $('flashBar').style.width = (p.stage === 'done' ? 100 : pct) + '%';
  const text = {
    connecting: 'Putting the ESP32 into its bootloader…',
    connected: `Found ${p.message}, writing…`,
    writing: `Writing ${pct}%`,
    verifying: 'Checking what was written…',
    written: 'Written, restarting…',
    done: 'Done. Reconnecting…',
    error: p.message,
  }[p.stage];
  $('flashMsg').textContent = text ?? '';
  if (p.stage === 'error') {
    $('flashBtn').disabled = false;
    toast(p.message, true);
  }
  if (p.stage === 'done') {
    $('flashBtn').disabled = false;
    setTimeout(() => $('connectBtn').click(), 1500);
  }
});

// ---------------------------------------------------------------- start

async function start() {
  await refreshPorts();
  await loadForwarding();
  renderLive();
  const { view } = await invoke('startup');
  if (view) {
    document.querySelector(`nav button[data-view="${view}"]`)?.click();
    if ($('port').value) $('connectBtn').click();
  }
}
start();
