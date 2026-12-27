'use strict';
const $ = (s, r = document) => r.querySelector(s), $$ = (s, r = document) => [...r.querySelectorAll(s)];
const app = $('#app'), API = '/api/v1/', TENANT = `${API}tenants/default/devices/`;
const remembered = key => { try { return localStorage.getItem(key); } catch { return null; } };
const remember = (key, value) => { try { localStorage.setItem(key, value); } catch { /* private window */ } };
let de = remembered('lang') === 'de';
const t = (a, b) => de ? a : b;
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => `&#${c.charCodeAt(0)};`);
const sleep = ms => new Promise(done => setTimeout(done, ms));

/* --- Server --- */

class Failure extends Error { constructor(status, detail, wait) { super(detail); this.status = status; this.wait = wait; } }

async function call(method, path, body) {
  let res;
  try {
    res = await fetch(path.startsWith('/') ? path : API + path, { method, headers: { 'X-FLK': '1', ...(body && { 'Content-Type': 'application/json' }) }, body: body && JSON.stringify(body) });
  } catch { throw new Failure(0, 'offline'); }
  const answer = await res.json().catch(() => ({}));
  if (res.ok) return answer;
  if (res.status === 401 && session !== 'login') { session = 'login'; draw(); }
  throw new Failure(res.status, typeof answer.detail === 'string' ? answer.detail : '', +res.headers.get('Retry-After'));
}

/* Turns what went wrong into a sentence. */
function sentence(error) {
  const text = error.message ?? '';
  if (error.status === 0) return t('Der Server antwortet nicht. Bitte noch einmal versuchen.', 'The server does not answer. Please try again.');
  if (error.status === 429) return t(`Zu viele falsche Passwörter. Bitte ${error.wait} Sekunden warten.`, `Too many wrong passwords. Please wait ${error.wait} seconds.`);
  if (/Wrong password/.test(text)) return t('Das Passwort ist falsch.', 'The password is wrong.');
  if (/does not offer/.test(text)) return t('Der Bildschirm bietet diese Auflösung nicht an.', 'The display does not offer this resolution.');
  if (/switched off/.test(text)) return t('Der Bildschirm ist ausgeschaltet.', 'The display is switched off.');
  if (/session is not running|no answer from the browser/.test(text)) return t('Der Browser auf dem Gerät antwortet nicht.', 'The browser on the device does not answer.');
  if (/unknown action/.test(text)) return t('Das Gerät kennt diesen Befehl noch nicht. Bitte zuerst aktualisieren.', 'The device does not know this command yet. Please update it first.');
  if (/broker unavailable/.test(text)) return t('Der Server startet gerade. Bitte noch einmal versuchen.', 'The server is starting. Please try again.');
  if (text === 'silent') return t('Das Gerät hat nicht geantwortet.', 'The device did not answer.');
  return t('Das hat nicht geklappt.', 'That did not work.') + (text ? ` (${text})` : '');
}

/* Waits until the device says what came of it. */
async function result(id, key) {
  for (let i = 0; i < 40; i++) {
    await sleep(i < 10 ? 200 : 500);
    try {
      const ack = await call('GET', `${TENANT}${id}/acks/${encodeURIComponent(key)}`);
      if (ack.ok) return ack;
      const rejected = Object.entries(ack.rejected ?? {})[0];
      throw new Failure(422, rejected ? rejected.join(': ') : ack.detail);
    } catch (error) { if (error.status !== 404) throw error; }
  }
  throw new Failure(504, 'silent');
}
const command = async (id, action, more = {}) => result(id, (await call('POST', `${TENANT}${id}/cmd`, { action, ...more })).id);
/* False if the device is offline and gets the settings later. */
async function change(device, fields) {
  Object.assign(device.pending, fields);
  const { id } = await call('PUT', `${TENANT}${device.id}/config`, fields);
  if (!online(device)) return false;
  await result(device.id, id);
  await refresh();
  return true;
}

/* --- State --- */

let session = null, version = '', devices = null, reachable = true;
let view = 'wall', cur = null, tab = 'display', note = '', text = '', only = 'all', chosen = new Set();
let pairing = null, typed = {}, busy = 0;

const online = d => !!d.state?.online;
const DEFAULTS = { player_url: '', resolution: 'auto', rotation: 0, display_power: 'on', schedule: { dark_start: '22:00', dark_end: '06:00', days: [] }, display_off_method: 'auto', volume: 40, muted: true, audio_output: 'auto', local_volume_keys: false, osk: 'auto', osk_layout: 'en', language: 'en', cookie_banner: 'off', save_passwords: true };
const settings = d => ({ ...DEFAULTS, ...d.state?.settings, ...d.pending });
const tall = d => settings(d).rotation % 180 !== 0;
const dark = d => online(d) && d.state.display_power === 'off';
const lang = () => de ? 'de-DE' : 'en-GB';
function moment(ms) {
  const at = new Date(ms), clock = at.toLocaleTimeString(lang(), { hour: '2-digit', minute: '2-digit' });
  const day = at.toDateString() === new Date().toDateString() ? t('heute', 'today') : at.toLocaleDateString(lang(), { day: 'numeric', month: 'long' });
  return t(`${day}, ${clock} Uhr`, `${day}, ${clock}`);
}
function trouble(d) {
  if (!d.state) return t('War noch nie verbunden', 'Has never been connected');
  if (!online(d)) return 'Offline' + (d.offline_since ? t(' seit ', ' since ') + moment(d.offline_since * 1000) : '');
  if (d.state.kiosk_service_active === false) return t('Der Browser läuft nicht', 'The browser is not running');
  if (d.state.page_state === 'unreachable') return t('Seite nicht erreichbar', 'Page cannot be reached');
  return d.state.display_error ? sentence({ message: d.state.display_error }) : '';
}
const calm = d => dark(d) ? t('Bildschirm ist aus', 'Display is off') : d.state.page_state === 'none' ? t('Keine Seite eingerichtet', 'No page configured') : t('Läuft', 'Running');

async function refresh() {
  try {
    devices = await call('GET', 'devices'); reachable = true;
    if (cur) cur = devices.find(d => d.id === cur.id) ?? null;
    chosen = new Set([...chosen].filter(id => devices.some(d => d.id === id)));
  } catch (error) { if (error.status === 401) return; reachable = false; }
}

/* --- Building blocks --- */

const btn = (k, label, x = '', more = '') => `<button class="btn ${x}" data-do="${k}" ${more}>${label}</button>`;
const sw = (k, on, label) => `<button class="sw" role="switch" aria-checked="${on === true}" aria-label="${label}" data-sw="${k}"><span>${on ? t('Ein', 'On') : t('Aus', 'Off')}</span><i></i></button>`;
const radio = (attribute, now, options) => options.map(([v, l]) => `<button role="radio" aria-checked="${String(now) === String(v)}" ${attribute}="${v}">${l}</button>`).join('');
const seg = (k, now, label, options, x = '') => `<div class="seg ${x}" role="radiogroup" aria-label="${label}" data-key="${k}">${radio('data-seg', now, options)}</div>`;
const row = (l, h, c, x = '') => `<div class="row ${x}"><div><div>${l}</div>${h ? `<div class="h">${h}</div>` : ''}</div>${c}</div>`;
const icon = r => `<svg viewBox="0 0 40 40" aria-hidden="true"><g transform="rotate(${r} 20 20)"><rect x="4" y="9" width="32" height="22"/><path d="M14 9h12" stroke-width="6"/></g></svg>`;
const mode = m => { const [s, hz] = m.split('@'); return s.replace('x', ' × ') + (hz ? `, ${hz} Hz` : ''); };
const picture = d => `${TENANT}${d.id}/screenshot?t=${encodeURIComponent(d.picture)}`;
const inside = d => (d.picture && !dark(d) ? `<img src="${picture(d)}" alt="">` : '') + (dark(d) ? `<span>${t('Bildschirm ist aus', 'Display is off')}</span>` : !online(d) && d.picture ? `<span>${t('letztes Bild', 'last picture')}</span>` : !d.picture ? `<span>${t('noch kein Bild', 'no picture yet')}</span>` : '');
const screen = (d, tag = 'div', more = '') => `<${tag} class="screen ${tall(d) ? 'tall' : ''} ${online(d) ? '' : 'old'}" data-size="${esc(d.state?.display_resolution)}" ${more}>${inside(d)}</${tag}>`;
const top_ = page => `<a class="skip" href="#main">${t('Zum Inhalt', 'Skip to content')}</a><header><button class="brand" data-go="" aria-label="${t('FLK, zur Übersicht', 'FLK, to the overview')}"><img src="/web/mark.svg" width="34" height="39" alt=""><span class="wide">FLK</span></button>
  <nav aria-label="${t('Bereiche', 'Sections')}"><button data-go="" ${page === 'wall' ? 'aria-current="page"' : ''}>${t('Geräte', 'Devices')}</button><button data-go="account" ${page === 'account' ? 'aria-current="page"' : ''}>${t('Konto', 'Account')}</button></nav>
  <button class="btn main" data-go="add" aria-label="${t('Gerät hinzufügen', 'Add device')}"><span class="wide">${t('Gerät hinzufügen', 'Add device')}</span><span class="narrow">${t('Hinzufügen', 'Add')}</span></button></header>
  ${reachable ? '' : `<p class="offline" role="alert">${t('Der Server antwortet nicht. Die Anzeige ist nicht mehr aktuell.', 'The server does not answer. This page is out of date.')}</p>`}`;

const COOKIES = {
  off: () => t('Banner bleiben stehen, bis jemand sie beantwortet.', 'Banners stay until somebody answers them.'),
  reject: () => t('Lehnt alles ab, was nicht nötig ist. Unbekannte Banner bleiben stehen.', 'Rejects everything that is not necessary. Unknown banners stay.'),
  accept: () => t('Stimmt allem zu, auch dem Tracking. Unbekannte Banner bleiben stehen.', 'Agrees to everything, including tracking. Unknown banners stay.'),
};
const cookieChoices = () => [['off', t('Anzeigen', 'Show')], ['reject', t('Ablehnen', 'Reject')], ['accept', t('Akzeptieren', 'Accept')]];

const TABS = {
  page: [t => t('Seite', 'Page'), (d, s) => row(`<label for="url">${t('Adresse', 'Address')}</label>`, '', `<div class="line"><input class="field" id="url" inputmode="url" value="${esc(typed.url ?? s.player_url)}" placeholder="https://" autocomplete="off" spellcheck="false">${btn('open', t('Öffnen', 'Open'), 'main')}</div>`, 'full')
    + row(t('Seite neu laden', 'Reload the page'), '', btn('reload', t('Neu laden', 'Reload'), '', online(d) ? '' : 'disabled'))
    + row(t('Passwörter speichern', 'Save passwords'), t('Wer die Festplatte ausbaut, kann sie lesen. An öffentlichen Orten besser ausschalten.', 'Whoever removes the disk can read them. Better switched off in public places.'), sw('save_passwords', s.save_passwords, t('Passwörter speichern', 'Save passwords')))
    + row(t('Cookie-Banner', 'Cookie banners'), COOKIES[s.cookie_banner]?.(), seg('cookie_banner', s.cookie_banner, t('Cookie-Banner', 'Cookie banners'), cookieChoices()), 'stack')],
  display: [t => t('Bildschirm', 'Display'), (d, s) => {
    const modes = d.state?.display_modes ?? [], all = s.resolution === 'auto' || modes.includes(s.resolution) ? modes : [s.resolution, ...modes];
    const now = s.resolution === 'auto' && d.state?.display_resolution ? ` (${mode(`${d.state.display_resolution}@${d.state.refresh_hz}`)})` : '';
    const names = t('Mo Di Mi Do Fr Sa So', 'Mo Tu We Th Fr Sa Su').split(' '), days = s.schedule.days?.length ? s.schedule.days : [0, 1, 2, 3, 4, 5, 6];
    const hint = { auto: t('Signal aus, dazu CEC, falls ein Adapter vorhanden ist.', 'Signal off, and CEC if there is an adapter.'), signal: t('Der Bildschirm geht selbst in Standby.', 'The display goes to standby by itself.'), cec: d.state?.cec_present ? t('Der Fernseher wird aus- und eingeschaltet.', 'The TV is switched off and on.') : t('Kein CEC-Adapter gefunden. Bis einer angeschlossen ist, bleibt der Bildschirm an.', 'No CEC adapter found. The display stays on until there is one.'), black: t('Die Seite läuft weiter, die Hintergrundbeleuchtung bleibt an.', 'The page keeps running, the backlight stays on.') };
    return row(t('Drehung', 'Rotation'), t('So hängt der Bildschirm. Der Balken ist die Oberkante des Bildes.', 'How the display hangs. The bar is the top edge of the picture.'), seg('rotation', s.rotation, t('Drehung', 'Rotation'), [0, 90, 180, 270].map(r => [r, icon(r) + r + '°']), 'turn'), 'stack')
      + row(t('Auflösung', 'Resolution'), t('Angeboten wird, was dieser Bildschirm kann.', 'The list shows what this display can do.'), `<select class="field" aria-label="${t('Auflösung', 'Resolution')}" data-sel="resolution"><option value="auto">${t('Automatisch', 'Automatic')}${esc(now)}</option>${all.map(m => `<option value="${esc(m)}" ${m === s.resolution ? 'selected' : ''}>${esc(mode(m))}</option>`).join('')}</select>`, 'stack')
      + row(t('Nachts dunkel', 'Dark at night'), '', sw('dark', s.display_power === 'schedule', t('Nachts dunkel', 'Dark at night')))
      + (s.display_power !== 'schedule' ? '' : row(t('Zeitspanne', 'Time span'), '', `<div class="pair"><input class="field" type="time" data-time="dark_start" value="${esc(s.schedule.dark_start)}" aria-label="${t('Dunkel ab', 'Dark from')}"> ${t('bis', 'to')} <input class="field" type="time" data-time="dark_end" value="${esc(s.schedule.dark_end)}" aria-label="${t('Dunkel bis', 'Dark until')}"></div>`, 'stack')
        + row(t('Tage', 'Days'), t('Gemeint ist der Abend, an dem es dunkel wird.', 'The evening on which it gets dark.'), `<div class="days" role="group" aria-label="${t('Tage', 'Days')}">${names.map((n, i) => `<button data-day="${i}" aria-pressed="${days.includes(i)}">${n}</button>`).join('')}</div>`, 'stack')
        + row(t('Art', 'Method'), hint[s.display_off_method], seg('display_off_method', s.display_off_method, t('Art', 'Method'), [['auto', t('Automatisch', 'Automatic')], ['signal', t('Signal aus', 'Signal off')], ['cec', 'CEC'], ['black', t('Schwarz', 'Black')]]), 'stack'));
  }],
  sound: [t => t('Ton', 'Sound'), (d, s) => row(t('Ton', 'Sound'), '', sw('sound', !s.muted, t('Ton', 'Sound')))
    + row(t('Lautstärke', 'Volume'), '', `<div class="pair"><input type="range" min="0" max="100" value="${+s.volume}" aria-label="${t('Lautstärke', 'Volume')}" ${s.muted ? 'disabled' : ''}><output>${+s.volume} %</output></div>`, 'stack')
    + row(t('Ausgabe', 'Output'), t('Automatisch nimmt den Bildschirm, wenn er Ton unterstützt.', 'Automatic uses the display if it supports sound.'), seg('audio_output', s.audio_output, t('Ausgabe', 'Output'), [['auto', t('Automatisch', 'Automatic')], ['hdmi', t('Bildschirm', 'Display')], ['analog', t('Klinke', 'Headphone jack')]]), 'stack')
    + row(t('Lautstärketasten am Gerät', 'Volume keys on the device'), t('Besucher können die Tasten einer angeschlossenen Tastatur benutzen.', 'Visitors can use the keys of an attached keyboard.'), sw('local_volume_keys', s.local_volume_keys, t('Lautstärketasten am Gerät', 'Volume keys on the device')))],
  keyboard: [t => t('Tastatur', 'Keyboard'), (d, s) => row(t('Bildschirmtastatur', 'On-screen keyboard'), { auto: t('Erscheint nur mit Touchscreen.', 'Appears only with a touchscreen.'), on: t('Erscheint bei jedem Textfeld.', 'Appears for every text field.'), off: t('Erscheint nie.', 'Never appears.') }[s.osk], seg('osk', s.osk, t('Bildschirmtastatur', 'On-screen keyboard'), [['auto', t('Automatisch', 'Automatic')], ['on', t('Ein', 'On')], ['off', t('Aus', 'Off')]]), 'stack')
    + row(t('Belegung', 'Layout'), '', seg('osk_layout', s.osk_layout, t('Belegung', 'Layout'), [['en', t('Englisch', 'English')], ['de', t('Deutsch', 'German')]]), 'stack')],
  device: [t => t('Gerät', 'Device'), d => {
    const off = online(d) ? '' : 'disabled', update = d.state?.last_update && new Date(d.state.last_update);
    return row(`<label for="name">Name</label>`, '', `<div class="line"><input class="field" id="name" maxlength="60" value="${esc(typed.name ?? d.name)}" autocomplete="off">${btn('rename', t('Speichern', 'Save'))}</div>`, 'full')
      + [[t('Geräte-ID', 'Device ID'), d.id], [t('IP-Adresse', 'IP address'), d.state?.ip ?? t('unbekannt', 'unknown')], ['FLK', d.state?.app_version ?? t('unbekannt', 'unknown')], ['Chromium', (d.state?.browser_version ?? t('unbekannt', 'unknown')).replace('Chromium ', '')]].map(([a, b]) => row(a, '', `<span class="mono">${esc(b)}</span>`)).join('')
      + row(t('Sprache am Gerät', 'Language on the device'), '', seg('language', settings(d).language, t('Sprache am Gerät', 'Language on the device'), [['en', 'English'], ['de', 'Deutsch']]))
      + row('Updates', update && !isNaN(update) ? t('Zuletzt ', 'Last ') + moment(+update) : t('Sonst jede Nacht um 3 Uhr', 'Otherwise every night at 3'), btn('update', t('Jetzt installieren', 'Install now'), '', off))
      + takenBack(d.state?.last_rollback)
      + row(t('PIN für die Einstellungen am Gerät', 'PIN for the settings on the device'), d.state?.settings_pin_set ? t('Eine vergessene PIN einfach neu festlegen.', 'If the PIN is forgotten, set a new one.') : t('Noch keine festgelegt.', 'None has been set yet.'), btn('pin', t('PIN festlegen', 'Set PIN'), '', off))
      + row(t('Protokoll', 'Log'), t('Für die Fehlersuche', 'For finding problems'), btn('log', t('Anzeigen', 'Show'), '', off))
      + row(t('Gerät entfernen', 'Remove the device'), t('Es zeigt seine Seite weiter, lässt sich aber nicht mehr von hier steuern.', 'It keeps showing its page but cannot be controlled from here any more.'), btn('remove', t('Entfernen', 'Remove')));
  }],
};

// An update that did not work and was taken back by the device.
function takenBack(rollback) {
  const at = typeof rollback?.at === 'string' ? new Date(rollback.at) : NaN;
  if (isNaN(at)) return '';
  const what = `${rollback.part === 'browser' ? 'Chromium' : 'FLK'} ${esc(String(rollback.version).slice(0, 30))}`;
  return row(t('Zurückgenommenes Update', 'Update taken back'), t(`${what} lief auf diesem Gerät nicht, ${moment(+at)}`, `${what} did not work on this device, ${moment(+at)}`), '');
}

/* --- Views --- */

const VIEWS = {
  wall() {
    if (!devices) return top_('wall') + `<main id="main"><p role="status">${t('Geräte werden geladen.', 'Loading the devices.')}</p></main>`;
    if (!devices.length) return top_('wall') + `<main id="main"><h1>${t('Noch kein Gerät', 'No device yet')}</h1><p class="sub">${t('Füge das erste Gerät hinzu, dann erscheint hier sein Bildschirm.', 'Add the first device, then its display appears here.')}</p><p class="gap"><button class="btn main" data-go="add">${t('Gerät hinzufügen', 'Add device')}</button></p></main>`;
    const bad = devices.filter(trouble).length;
    const list = devices.filter(d => (d.name + ' ' + d.id).toLowerCase().includes(text.toLowerCase()) && (only === 'all' || trouble(d)));
    const count = devices.length === 1 ? t('1 Gerät', '1 device') : t(`${devices.length} Geräte`, `${devices.length} devices`);
    const need = bad === 1 ? t('1 braucht Aufmerksamkeit', '1 needs attention') : t(`${bad} brauchen Aufmerksamkeit`, `${bad} need attention`);
    return top_('wall') + `<main id="main"><div class="tools"><div><h1>${count}</h1><p class="${bad ? 'warn' : 'sub'}">${bad ? need : t('Alles in Ordnung', 'Everything is fine')}</p></div>
      <div class="find"><input class="field" type="search" id="search" placeholder="${t('Name oder ID', 'Name or ID')}" aria-label="${t('Geräte suchen', 'Search devices')}" value="${esc(text)}"><div class="seg" role="radiogroup" aria-label="${t('Anzeigen', 'Show')}">${radio('data-only', only, [['all', t('Alle', 'All')], ['bad', t('Probleme', 'Problems')]])}</div></div></div>
      ${list.length ? `<ul class="wall">${list.map(d => `<li class="${tall(d) ? 'tall' : ''} ${chosen.has(d.id) ? 'chosen' : ''}">${screen(d, 'button', `data-go="device/${d.id}" aria-label="${esc(d.name)} ${t('öffnen', 'open')}"`)}
        <div class="label"><b>${esc(d.name)}</b><input class="pick" type="checkbox" data-pick="${d.id}" ${chosen.has(d.id) ? 'checked' : ''} aria-label="${esc(d.name)} ${t('auswählen', 'select')}"><span class="mono">${d.id}</span><p class="${trouble(d) ? 'warn' : ''}">${esc(trouble(d) || calm(d))}</p></div></li>`).join('')}</ul>` : `<p class="far">${t('Kein Gerät passt dazu.', 'No device matches.')} <button class="link" data-do="clear">${t('Suche zurücksetzen', 'Reset the search')}</button></p>`}
      <p class="toast" role="status">${esc(note)}</p>
      ${chosen.size ? `<div class="bulk" role="region" aria-label="${t('Auswahl', 'Selection')}"><b>${chosen.size} ${t('ausgewählt', 'selected')}</b>${btn('all-off', t('Bildschirm aus', 'Display off'))}${btn('all-on', t('Bildschirm ein', 'Display on'))}${btn('all-mute', t('Ton aus', 'Sound off'))}${btn('all-set', t('Einstellung ändern', 'Change a setting'), 'main')}${btn('none', t('Auswahl aufheben', 'Clear selection'))}</div>` : ''}</main>`;
  },
  device() {
    if (!devices) return VIEWS.wall();
    if (!cur) return top_('wall') + `<main id="main"><h1>${t('Dieses Gerät gibt es hier nicht', 'This device does not exist here')}</h1><p class="gap"><button class="btn main" data-go="">${t('Alle Geräte', 'All devices')}</button></p></main>`;
    const d = cur, off = online(d) ? '' : 'disabled', taken = d.picture && Date.parse(d.picture);
    return top_('wall') + `<main id="main"><button class="crumb" data-go="">${t('Alle Geräte', 'All devices')}</button><div class="device"><div class="look">${screen(d)}
      <div class="shot"><span>${taken ? t('Bild von ', 'Picture from ') + moment(taken) : ''}</span>${btn('shot', t('Neues Bild', 'New picture'), '', off || (dark(d) ? 'disabled' : ''))}</div>
      <div class="now">${btn('identify', t('Kennung zeigen', 'Show ID'), '', off)}${btn('restart', t('Neu starten', 'Restart'), '', off)}${btn('off', t('Bildschirm aus', 'Display off'), '', off)}${btn('on', t('Bildschirm ein', 'Display on'), '', off)}</div></div>
    <div><div class="name"><h1>${esc(d.name)}</h1><span class="mono sub">${d.id}</span></div><p class="${trouble(d) ? 'warn' : 'sub'}">${esc(trouble(d) || calm(d))}${online(d) ? '' : t('. Änderungen kommen an, sobald es verbunden ist.', '. Changes arrive as soon as it is connected.')}</p>
      <div class="tabs" role="tablist" aria-label="${t('Einstellungen', 'Settings')}">${Object.entries(TABS).map(([k, [name]]) => `<button role="tab" id="tab-${k}" aria-selected="${k === tab}" aria-controls="pane" tabindex="${k === tab ? 0 : -1}" data-tab="${k}">${name(t)}</button>`).join('')}</div><p class="toast" role="status">${esc(note)}</p><div role="tabpanel" id="pane" aria-labelledby="tab-${tab}">${TABS[tab][1](d, settings(d))}</div></div></div></main>`;
  },
  add() {
    const here = ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname), minutes = Math.ceil((pairing?.seconds ?? 0) / 60);
    return top_('add') + `<main id="main" class="slim"><h1>${t('Gerät hinzufügen', 'Add device')}</h1><p class="sub">${t('Am Gerät die Einstellungen öffnen: Strg+Alt+S drücken oder die Ecke oben links 5 Sekunden halten. Dann unter „Gerät“ auf „Mit Server verbinden“ gehen und beides eintippen.', 'Open the settings on the device: press Ctrl+Alt+S or hold the top left corner for 5 seconds. Then choose “Connect to a server” under “Device” and type both.')}</p>
      <ol class="steps"><li><span class="sub">${t('Serveradresse', 'Server address')}</span><span class="big mono">${esc(location.host)}</span>${here ? `<p class="notice">${t('Diese Adresse gilt nur auf diesem Computer. Öffne die Verwaltung über die Adresse, unter der andere Geräte den Server erreichen.', 'This address only works on this computer. Open this website with the address that other devices use for the server.')}</p>` : ''}</li>
      <li>${pairing?.code ? `<span class="sub">${t(`Code, gilt noch ${minutes} ${minutes === 1 ? 'Minute' : 'Minuten'} und für ein Gerät`, `Code, valid for ${minutes} more ${minutes === 1 ? 'minute' : 'minutes'} and one device`)}</span><div class="code">${pairing.code.slice(0, 3)} ${pairing.code.slice(3)}</div>` : `<span class="sub">Code</span><span class="big">${pairing ? t('Der Code ist nicht mehr gültig.', 'The code is not valid any more.') : esc(note) || t('Wird erzeugt.', 'Being created.')}</span>`}</li></ol>
      <p class="gap" role="status">${pairing?.code ? t('Wartet auf das Gerät. Es erscheint hier von selbst.', 'Waiting for the device. It appears here by itself.') : ''}</p><p class="gap">${btn('code', t('Neuen Code erzeugen', 'Create a new code'))}</p></main>`;
  },
  account: () => top_('account') + `<main id="main" class="slim"><h1>${t('Konto', 'Account')}</h1><p class="toast" role="status">${esc(note)}</p>
    ${row(t('Darstellung', 'Appearance'), '', `<div class="seg" role="radiogroup" aria-label="${t('Darstellung', 'Appearance')}">${radio('data-theme', remembered('theme') === 'light' ? 'light' : 'dark', [['dark', t('Dunkel', 'Dark')], ['light', t('Hell', 'Light')]])}</div>`)}
    ${row(t('Sprache', 'Language'), '', `<div class="seg" role="radiogroup" aria-label="${t('Sprache', 'Language')}">${radio('data-lang', de ? 'de' : 'en', [['en', 'English'], ['de', 'Deutsch']])}</div>`)}
    ${row(t('Passwort', 'Password'), t('Danach müssen sich alle anderen Browser neu anmelden.', 'All other browsers have to sign in again afterwards.'), btn('password', t('Passwort ändern', 'Change password')))}
    ${row(t('Sicherung', 'Backup'), t('Geräte, Namen und Zugänge in einer Datei', 'Devices, names and credentials in one file'), btn('backup', t('Sicherung laden', 'Download backup')))}
    ${row('Version', '', `<span class="mono">${esc(version)}</span>`)}${row(t('Lizenz', 'License'), '', 'AGPL-3.0')}<p class="gap">${btn('logout', t('Abmelden', 'Sign out'))}</p></main>`,
};

function doorway() {
  const mark = '<div class="mark"><img src="/web/mark.svg" width="220" height="251" alt=""><b>FLK</b><small>Ferrum Linux Kiosk</small></div>';
  const page = inner => `<main id="main" class="sign">${mark}${inner}</main>`;
  if (session === 'setup') return page(`<form class="form" id="setup" novalidate><h1>${t('Passwort festlegen', 'Set a password')}</h1><p class="sub">${t('Beim ersten Start legst du das Passwort für die Verwaltung fest.', 'On the first start you set the password for the management.')}</p><label for="p1">${t('Passwort, mindestens 12 Zeichen', 'Password, at least 12 characters')}</label><input class="field" id="p1" type="password" autocomplete="new-password"><label for="p2">${t('Passwort wiederholen', 'Repeat the password')}</label><input class="field" id="p2" type="password" autocomplete="new-password"><button class="btn main">${t('Festlegen und anmelden', 'Set and sign in')}</button><p class="toast warn" role="alert"></p></form>`);
  if (session === 'login') return page(`<form class="form" id="login" novalidate><h1>${t('Anmelden', 'Sign in')}</h1><label for="p1">${t('Passwort', 'Password')}</label><input class="field" id="p1" type="password" autocomplete="current-password"><button class="btn main">${t('Anmelden', 'Sign in')}</button><p class="toast warn" role="alert"></p></form>`);
  if (session === 'setup_closed') return page(`<div class="form"><h1>${t('Bitte den Server neu starten', 'Please restart the server')}</h1><p class="sub">${t('Aus Sicherheitsgründen lässt sich das Passwort nur in den ersten 30 Minuten nach einem Start festlegen.', 'For security reasons the password can only be set within 30 minutes after a start.')}</p>${btn('retry', t('Neu laden', 'Reload'), 'main')}</div>`);
  return page(`<div class="form"><h1>${reachable ? t('Einen Moment', 'One moment') : t('Der Server antwortet nicht', 'The server does not answer')}</h1><p class="sub" role="status">${reachable ? t('Die Verwaltung wird geladen.', 'The management is loading.') : t('Es wird weiter versucht.', 'Still trying.')}</p></div>`);
}

let shown = '';
function draw(focus) {
  document.documentElement.lang = de ? 'de' : 'en';
  document.documentElement.classList.toggle('light', remembered('theme') === 'light');
  document.title = session === 'open' && view === 'device' && cur ? `${cur.name} · FLK` : 'FLK';
  const html = session === 'open' ? VIEWS[view]() : doorway();
  // Whoever is typing keeps the field and the cursor.
  const field = document.activeElement?.matches('#url, #name') ? document.activeElement : null, at = field?.selectionStart, until = field?.selectionEnd;
  if (html !== shown) {
    const pictures = new Map($$('.screen img', app).map(i => [i.src, i]));
    app.innerHTML = shown = html;
    // Pictures that are already there would flicker otherwise.
    for (const image of $$('.screen img', app)) {
      if (pictures.has(image.src)) image.replaceWith(pictures.get(image.src)); else image.onerror = () => image.remove();
    }
    for (const s of $$('.screen', app)) {
      const [w, h] = (s.dataset.size ?? '').split('x').map(Number);
      if (w > 0 && h > 0) s.style.aspectRatio = s.classList.contains('tall') ? `${h} / ${w}` : `${w} / ${h}`;
    }
  }
  const same = field && $('#' + field.id, app);
  if (same) { same.focus(); if (same.type === 'text') same.setSelectionRange(at, until); }
  else if (focus) $(focus, app)?.focus();
}
const say = (message, focus) => { note = message; draw(focus); };

/* --- Dialogs --- */

function ask(title, body, yes, then, wide) {
  const d = $('#ask'); d.className = wide ? 'wide-box' : '';
  d.innerHTML = `<form><h2>${title}</h2><div class="gap">${body}</div><p class="alert" role="alert"></p><div class="acts">${then ? `<button class="btn" type="button" data-x>${t('Abbrechen', 'Cancel')}</button>` : ''}<button class="btn main">${yes}</button></div></form>`;
  const back = document.activeElement?.dataset?.do;
  // The event comes late, the dialog may already show the next question.
  d.onclose = () => { if (d.open) return; d.innerHTML = ''; if (back) $(`[data-do="${back}"]`, app)?.focus(); };
  $('form', d).onsubmit = async e => {
    e.preventDefault();
    if (!then) return d.close();
    const button = $('.main', d); button.disabled = true;
    const wrong = await then(d);
    if (!d.open) return;
    button.disabled = false;
    if (wrong) $('.alert', d).textContent = wrong; else d.close();
  };
  $('[data-x]', d)?.addEventListener('click', () => d.close());
  d.showModal();
}

/* Runs something on several devices at once. */
async function each(work, done) {
  const targets = devices.filter(d => chosen.has(d.id));
  const results = await Promise.all(targets.map(d => work(d).then(now => now === false ? 'later' : 'ok', () => 'failed')));
  const names = kind => targets.filter((_, i) => results[i] === kind).map(d => d.name).join(', ');
  const parts = [];
  if (results.includes('ok')) parts.push(`${done}: ${names('ok')}.`);
  if (results.includes('later')) parts.push(t('Kommt an, sobald verbunden: ', 'Arrives once connected: ') + names('later') + '.');
  if (results.includes('failed')) parts.push(t('Nicht geklappt: ', 'Did not work: ') + names('failed') + '.');
  await refresh(); say(parts.join(' '));
}

const BULK = {
  player_url: [() => t('Adresse der Seite', 'Address of the page'), () => `<label for="v">${t('Adresse', 'Address')}</label><input class="field" id="v" type="url" placeholder="https://" autocomplete="off">`, d => ({ player_url: address($('#v', d).value) })],
  schedule: [() => t('Nachts dunkel', 'Dark at night'), () => `<label for="v">${t('Zeitspanne, jeden Tag', 'Time span, every day')}</label><div class="pair"><input class="field" id="v" type="time" value="22:00" aria-label="${t('Dunkel ab', 'Dark from')}"> ${t('bis', 'to')} <input class="field" id="w" type="time" value="06:00" aria-label="${t('Dunkel bis', 'Dark until')}"></div>`, d => ({ display_power: 'schedule', schedule: { dark_start: $('#v', d).value, dark_end: $('#w', d).value, days: [] } })],
  volume: [() => t('Lautstärke', 'Volume'), () => `<label for="v">${t('Lautstärke von 0 bis 100, schaltet den Ton ein', 'Volume from 0 to 100, switches the sound on')}</label><input class="field" id="v" type="number" min="0" max="100" value="40">`, d => ({ volume: Math.min(100, Math.max(0, Math.round(+$('#v', d).value || 0))), muted: false })],
  cookie_banner: [() => t('Cookie-Banner', 'Cookie banners'), () => `<label for="v">${t('Cookie-Banner', 'Cookie banners')}</label><select class="field" id="v">${cookieChoices().map(([v, l]) => `<option value="${v}">${l}</option>`).join('')}</select>`, d => ({ cookie_banner: $('#v', d).value })],
  rotation: [() => t('Drehung', 'Rotation'), () => `<label for="v">${t('Drehung', 'Rotation')}</label><select class="field" id="v">${[0, 90, 180, 270].map(r => `<option value="${r}">${r}°</option>`).join('')}</select>`, d => ({ rotation: +$('#v', d).value })],
};
function bulkDialog() {
  ask(t(`Einstellung für ${chosen.size} Geräte`, `Setting for ${chosen.size} devices`), `<label for="which">${t('Was soll überall gleich sein?', 'What should be the same everywhere?')}</label><select class="field" id="which">${Object.entries(BULK).map(([k, [name]]) => `<option value="${k}">${name()}</option>`).join('')}</select><div id="value"></div>`, t('Übernehmen', 'Apply'), async d => {
    const fields = BULK[$('#which', d).value][2](d);
    if ('player_url' in fields && !valid(fields.player_url)) return t('Diese Adresse ist nicht gültig.', 'This address is not valid.');
    if (fields.schedule && !(fields.schedule.dark_start && fields.schedule.dark_end)) return t('Bitte beide Zeiten eintragen.', 'Please enter both times.');
    await each(device => change(device, fields), t('Übernommen', 'Applied'));
  });
  const which = $('#which'), fill = () => $('#value').innerHTML = BULK[which.value][1]();
  which.onchange = fill; fill();
}

/* --- Actions --- */

const address = text => { const url = text.trim(); return url && !/^[a-z]+:/i.test(url) ? 'https://' + url : url; };
const valid = url => url === '' || /^https?:\/\/[^\s/]+\S*$/.test(url);
async function save(fields, focus) {
  const device = cur; busy++;
  try {
    say(t('Wird gespeichert.', 'Saving.'), focus);
    const now = change(device, fields); draw(focus);
    note = await now ? t('Gespeichert, das Gerät hat es übernommen.', 'Saved, the device has applied it.') : t('Gespeichert. Das Gerät übernimmt es, sobald es verbunden ist.', 'Saved. The device applies it as soon as it is connected.');
    if ('rotation' in fields || 'player_url' in fields || 'resolution' in fields) setTimeout(shoot, 2500, device);
    return true;
  } catch (error) { note = sentence(error); await refresh(); return false; }
  finally { busy--; if (cur?.id === device.id) draw(focus); }
}
async function run(action, more, done, focus) {
  const device = cur; busy++;
  try { say('', focus); const ack = await command(device.id, action, more); note = done; return ack; }
  catch (error) { note = sentence(error); return null; }
  finally { await refresh(); busy--; if (cur?.id === device.id) draw(focus); }
}
const shooting = new Set(), tried = new Map();
async function shoot(d) {
  if (!d || !online(d) || dark(d) || shooting.has(d.id)) return;
  shooting.add(d.id); tried.set(d.id, Date.now());
  try { await command(d.id, 'screenshot'); await refresh(); if (!editing()) draw(); }
  catch { /* the old picture stays, with its time */ }
  finally { shooting.delete(d.id); }
}
/* Pictures are only taken while somebody is looking. */
function look() {
  const visible = view === 'wall' ? devices ?? [] : view === 'device' ? [cur] : [];
  for (const d of visible) if (d && Date.now() - (tried.get(d.id) ?? 0) > (d.picture ? 30000 : 10000)) shoot(d);
}
async function newCode() {
  try { pairing = await call('POST', 'pairing'); note = ''; } catch (error) { pairing = null; note = sentence(error); }
  draw();
}

const DO = {
  retry: () => location.reload(),
  clear: () => { text = ''; only = 'all'; draw('#search'); },
  none: () => { chosen.clear(); draw(); },
  code: newCode,
  async open() {
    const url = address($('#url').value);
    if (!valid(url)) return say(t('Diese Adresse ist nicht gültig. Sie muss mit https:// oder http:// beginnen.', 'This address is not valid. It must start with https:// or http://.'), '#url');
    typed.url = url;
    if (await save({ player_url: url }, '#url')) typed = {};
  },
  reload: () => run('reload', {}, t('Die Seite wurde neu geladen.', 'The page has been reloaded.'), '[data-do=reload]'),
  async shot() { if (await run('screenshot', {}, t('Neues Bild ist da.', 'New picture taken.'), '[data-do=shot]')) draw(); },
  identify: () => run('identify', {}, t('Kennung und IP-Adresse stehen 30 Sekunden auf dem Bildschirm.', 'ID and IP address are on the display for 30 seconds.'), '[data-do=identify]'),
  off: () => run('display_off', {}, t('Der Bildschirm ist aus.', 'The display is off.'), '[data-do=off]'),
  async on() { const d = cur; if (await run('display_on', {}, t('Der Bildschirm ist an.', 'The display is on.'), '[data-do=on]')) setTimeout(shoot, 3000, d); },
  async rename() {
    const name = $('#name').value.trim(), device = cur;
    if (!name) return say(t('Der Name darf nicht leer sein.', 'The name must not be empty.'), '#name');
    try { await call('PATCH', `devices/${device.id}`, { name }); typed = {}; await refresh(); say(t('Name gespeichert.', 'Name saved.'), '#name'); } catch (error) { say(sentence(error), '#name'); }
  },
  restart: () => ask(t(`${esc(cur.name)} neu starten?`, `Restart ${esc(cur.name)}?`), t('Der Bildschirm bleibt etwa eine Minute dunkel.', 'The display stays dark for about a minute.'), t('Neu starten', 'Restart'), async () => { await run('reboot', {}, t('Das Gerät startet neu.', 'The device restarts.')); }),
  update: () => ask(t('Updates jetzt installieren?', 'Install updates now?'), t('Das dauert einige Minuten. Danach startet das Gerät neu.', 'This takes some minutes. The device restarts afterwards.'), t('Installieren', 'Install'), async () => { await run('update_now', {}, t('Die Updates werden installiert.', 'The updates are being installed.')); }),
  pin: () => ask(t('Neue PIN', 'New PIN'), `<label for="v">${t('4 bis 8 Ziffern', '4 to 8 digits')}</label><input class="field mono" id="v" inputmode="numeric" maxlength="8" autocomplete="off">`, t('Festlegen', 'Set'), async d => {
    const pin = $('#v', d).value;
    if (!/^[0-9]{4,8}$/.test(pin)) return t('Die PIN muss aus 4 bis 8 Ziffern bestehen.', 'The PIN must have 4 to 8 digits.');
    await run('set_pin', { pin }, t('PIN festgelegt.', 'PIN set.'));
  }),
  async log() { const ack = await run('logs', {}, '', '[data-do=log]'); if (ack) ask(t('Protokoll', 'Log'), `<pre class="log" tabindex="0">${esc(ack.detail)}</pre>`, t('Schließen', 'Close'), null, true); },
  remove: () => ask(t(`${esc(cur.name)} entfernen?`, `Remove ${esc(cur.name)}?`), t('Zum Steuern muss es danach neu hinzugefügt werden.', 'It has to be added again to control it.'), t('Entfernen', 'Remove'), async () => {
    try { await call('DELETE', `devices/${cur.id}`); await refresh(); go(''); } catch (error) { return sentence(error); }
  }),
  'all-off': () => each(d => command(d.id, 'display_off'), t('Bildschirm aus', 'Display off')),
  'all-on': () => each(d => command(d.id, 'display_on'), t('Bildschirm ein', 'Display on')),
  'all-mute': () => each(d => change(d, { muted: true }), t('Ton aus', 'Sound off')),
  'all-set': bulkDialog,
  password: () => ask(t('Passwort ändern', 'Change password'), `<label for="old">${t('Bisheriges Passwort', 'Current password')}</label><input class="field" id="old" type="password" autocomplete="current-password"><label for="p1">${t('Neues Passwort, mindestens 12 Zeichen', 'New password, at least 12 characters')}</label><input class="field" id="p1" type="password" autocomplete="new-password"><label for="p2">${t('Neues Passwort wiederholen', 'Repeat the new password')}</label><input class="field" id="p2" type="password" autocomplete="new-password">`, t('Ändern', 'Change'), async d => {
    const wrong = unfit($('#p1', d).value, $('#p2', d).value); if (wrong) return wrong;
    try { await call('PUT', 'password', { current: $('#old', d).value, password: $('#p1', d).value }); say(t('Das Passwort ist geändert.', 'The password has been changed.')); } catch (error) { return sentence(error); }
  }),
  backup: () => ask(t('Sicherung laden?', 'Download the backup?'), t('Die Datei enthält die Zugänge deiner Geräte. Bewahre sie sicher auf.', 'The file contains the credentials of your devices. Keep it in a safe place.'), t('Laden', 'Download'), async () => { location.assign(API + 'backup'); }),
  async logout() { try { await call('DELETE', 'session'); } catch (error) { if (error.status !== 401) return say(sentence(error)); } session = 'login'; devices = null; draw('#p1'); },
};
const unfit = (a, b) => [...a].length < 12 ? t('Das Passwort ist zu kurz.', 'The password is too short.') : a !== b ? t('Die beiden Passwörter sind verschieden.', 'The two passwords are different.') : '';

/* --- Navigation --- */

const go = path => { if (location.hash.slice(1) === path) route(); else location.hash = path; };
function route() {
  const [page, id, part] = location.hash.slice(1).split('/');
  const before = view + cur?.id;
  view = ['device', 'add', 'account'].includes(page) ? page : 'wall';
  tab = part in TABS ? part : 'display';
  cur = view === 'device' ? devices?.find(d => d.id === id) ?? (devices ? null : { id }) : null;
  if (cur && !cur.name) cur = null;
  note = ''; typed = {};
  if (view + cur?.id !== before) scrollTo(0, 0);
  if (view === 'add') { pairing = null; if (session === 'open') newCode(); }
  if (!document.hidden) look();
  draw();
}
addEventListener('hashchange', route);

document.addEventListener('click', async e => {
  const b = e.target.closest('button, .pick'); if (!b || b.closest('dialog')) return; const d = b.dataset;
  if ('go' in d) go(d.go);
  if (d.do) DO[d.do]();
  if (d.pick) { chosen.has(d.pick) ? chosen.delete(d.pick) : chosen.add(d.pick); note = ''; draw(`[data-pick="${d.pick}"]`); }
  if (d.only) { only = d.only; draw(`[data-only=${only}]`); }
  if (d.theme) { remember('theme', d.theme); draw(`[data-theme=${d.theme}]`); }
  if (d.lang) { de = d.lang === 'de'; remember('lang', d.lang); draw(`[data-lang=${d.lang}]`); }
  if (d.tab) openTab(d.tab);
  if (!cur) return;
  const s = settings(cur);
  if (d.sw) { const on = b.getAttribute('aria-checked') !== 'true'; save(d.sw === 'sound' ? { muted: !on } : d.sw === 'dark' ? { display_power: on ? 'schedule' : 'on' } : { [d.sw]: on }, `[data-sw=${d.sw}]`); }
  if ('seg' in d) { const key = b.parentNode.dataset.key; if (String(s[key]) !== d.seg) save({ [key]: key === 'rotation' ? +d.seg : d.seg }, `[data-key=${key}] [data-seg="${d.seg}"]`); }
  if (d.day) {
    const all = [0, 1, 2, 3, 4, 5, 6], now = s.schedule.days?.length ? s.schedule.days : all, day = +d.day;
    const days = now.includes(day) ? now.filter(x => x !== day) : [...now, day].sort();
    if (!days.length) return say(t('Mindestens ein Tag muss bleiben. Ganz ausschalten geht mit „Nachts dunkel“.', 'At least one day has to stay. Use “Dark at night” to switch it off.'), `[data-day="${day}"]`);
    save({ schedule: { ...s.schedule, days: days.length === 7 ? [] : days } }, `[data-day="${day}"]`);
  }
});
function openTab(name) { tab = name; note = ''; typed = {}; history.replaceState(null, '', `#device/${cur.id}/${tab}`); draw(`[data-tab=${tab}]`); }
document.addEventListener('keydown', e => {
  if (e.target.id === 'url' && e.key === 'Enter') DO.open();
  if (e.target.id === 'name' && e.key === 'Enter') DO.rename();
  const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
  if (step && e.target.dataset?.tab) { const keys = Object.keys(TABS); openTab(keys[(keys.indexOf(tab) + step + keys.length) % keys.length]); }
});
document.addEventListener('input', e => {
  if (e.target.id === 'search') { text = e.target.value; const at = e.target.selectionStart; draw('#search'); $('#search').setSelectionRange(at, at); }
  if (e.target.id === 'url' || e.target.id === 'name') typed[e.target.id] = e.target.value;
  if (e.target.type === 'range') $('output').textContent = e.target.value + ' %';
});
document.addEventListener('change', e => {
  const d = e.target.dataset; if (!cur || e.target.closest('dialog')) return;
  if (e.target.type === 'range') save({ volume: +e.target.value }, 'input[type=range]');
  if (d.sel) save({ [d.sel]: e.target.value }, `[data-sel=${d.sel}]`);
  if (d.time && e.target.value) save({ schedule: { ...settings(cur).schedule, [d.time]: e.target.value } }, `[data-time=${d.time}]`);
});
document.addEventListener('submit', async e => {
  const form = e.target.id; if (form !== 'setup' && form !== 'login') return;
  e.preventDefault();
  const password = $('#p1').value, alert = $('.toast', e.target), button = $('.main', e.target);
  const wrong = form === 'setup' ? unfit(password, $('#p2').value) : '';
  if (wrong) { alert.textContent = wrong; return; }
  button.disabled = true;
  try { await call('POST', form === 'setup' ? 'setup' : 'session', { password }); await begin(); }
  catch (error) { button.disabled = false; alert.textContent = error.status === 409 ? t('Das Passwort wurde schon festgelegt. Bitte neu laden.', 'The password has already been set. Please reload.') : sentence(error); $('#p1').select(); }
});

/* --- Keeping up to date --- */

const editing = () => busy || $('#ask').open || document.activeElement?.matches('#url, #name, #search, select, input[type=time], input[type=range]');
async function begin() {
  try { const answer = await call('GET', 'session'); session = answer.state; version = answer.version ?? ''; reachable = true; }
  catch { reachable = false; draw(); return void setTimeout(begin, 3000); }
  if (session === 'open') { await refresh(); route(); } else draw('#p1');
}
async function tick() {
  if (session !== 'open' || document.hidden) return;
  if (view === 'add') {
    if (pairing?.code) try { pairing = await call('GET', 'pairing'); } catch { /* shown by refresh */ }
    if (pairing?.connected) {
      const id = pairing.connected; pairing = null; await refresh(); go(`device/${id}/device`);
      return void setTimeout(() => say(t('Verbunden. Gib dem Gerät jetzt einen Namen.', 'Connected. Now give the device a name.'), '#name'), 100);
    }
  }
  await refresh();
  look();
  if (session === 'open' && !editing()) { const f = document.activeElement; draw(f?.id ? `#${f.id}` : keep(f)); }
}
/* A selector for the element that has the focus, so that it does not get lost. */
function keep(f) {
  const [key, value] = Object.entries(f?.dataset ?? {})[0] ?? []; if (!key || !app.contains(f)) return;
  return (f.parentNode.dataset.key ? `[data-key=${f.parentNode.dataset.key}] ` : '') + `${f.tagName}[data-${key}="${CSS.escape(value)}"]`;
}
setInterval(tick, 3000);
draw(); begin();
