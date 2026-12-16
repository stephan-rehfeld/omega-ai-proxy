// Omega AI Proxy – Oberfläche. Eine kleine Single-Page-App ohne Bibliotheken über der
// Verwaltungs-API unter /omega/api. Inhalte vom Server kommen nur als Text ins DOM.
'use strict';

// ---------- Sprache ----------

// Alle Texte stehen in den Sprachdateien (proxy/lang/*.json), hier nur ihre Schlüssel. Die
// Sprache der Installation steht im lang-Attribut der Seite; wer eine eigene gewählt hat, hat sie
// in /me, und localStorage merkt sie sich für die Anmeldeseite.
const LANG_KEY = 'omega.lang';
const I18N = { lang: null, texts: {}, fallback: {}, locale: 'de-DE', plural: new Intl.PluralRules('de-DE') };
const installLang = document.documentElement.lang || 'de';

/** Text zum Schlüssel; {name} wird durch vars.name ersetzt */
function t(key, vars) {
  let s = I18N.texts[key];
  if (s === undefined) s = I18N.fallback[key];
  if (s === undefined) return key;
  return vars ? s.replace(/\{(\w+)\}/g, (m, k) => (k in vars ? String(vars[k]) : m)) : s;
}
/** Wie t, aber mit Mengenangabe: Schlüssel key.one, key.other …; {n} ist die formatierte Zahl */
function tn(key, n, vars) {
  const form = I18N.plural.select(n);
  return t(key + '.' + (I18N.texts[key + '.' + form] !== undefined || I18N.fallback[key + '.' + form] !== undefined ? form : 'other'), { n: num(n), ...vars });
}
/** Wie t, aber Platzhalter dürfen Elemente sein; liefert eine Liste für h() */
function tx(key, vars) {
  return t(key).split(/(\{\w+\})/).filter((p) => p !== '').map((p) => {
    const m = /^\{(\w+)\}$/.exec(p);
    return m && m[1] in vars ? vars[m[1]] : p;
  });
}
const loc = () => I18N.locale;
/** Tag und Monat aus "JJJJ-MM-TT" in der Schreibweise der Sprache: 26.11. bzw. 26/11 */
const shortDate = (iso) => {
  const [y, m, d] = iso.split('-').map(Number);
  return new Date(y, m - 1, d).toLocaleDateString(loc(), { day: '2-digit', month: '2-digit' });
};
/** Tag im Monat für Kalenderköpfe: 26. bzw. 26 */
const dayOfMonth = (date) => (loc().startsWith('de') ? date.getDate() + '.' : String(date.getDate()));

async function fetchTexts(lang) {
  const res = await fetch('/omega/assets/lang-' + encodeURIComponent(lang) + '.json', { credentials: 'same-origin' });
  if (!res.ok) throw new Error(res.statusText);
  return res.json();
}

/** Lädt eine Sprache; unbekannte oder nicht ladbare fallen auf die der Installation zurück */
async function useLanguage(lang) {
  if (!lang || lang === I18N.lang) return;
  let texts;
  try { texts = await fetchTexts(lang); } catch {
    if (lang === installLang) return;
    return useLanguage(installLang);
  }
  if (lang !== 'de' && !Object.keys(I18N.fallback).length) {
    try { I18N.fallback = await fetchTexts('de'); } catch { /* dann eben die Schlüssel */ }
  }
  I18N.lang = lang;
  I18N.texts = texts;
  I18N.locale = texts._locale || lang;
  I18N.plural = new Intl.PluralRules(I18N.locale);
  numberFormat = null;
  document.documentElement.lang = lang;
  try { localStorage.setItem(LANG_KEY, lang); } catch { /* nur Komfort */ }
}
function rememberedLanguage() {
  try { return localStorage.getItem(LANG_KEY); } catch { return null; }
}

/** Beschriftungen zu festen Kürzeln in der aktuellen Sprache: ROLE.admin, Object.entries(ROLE) */
function labels(prefix, keys) {
  const has = (k) => typeof k === 'string' && keys.includes(k);
  return new Proxy({}, {
    get: (_, k) => (has(k) ? t(prefix + '.' + k) : undefined),
    has: (_, k) => has(k),
    ownKeys: () => keys,
    getOwnPropertyDescriptor: (_, k) => (has(k) ? { enumerable: true, configurable: true, value: t(prefix + '.' + k) } : undefined),
  });
}

// ---------- Werkzeuge ----------

const app = document.getElementById('app');
const state = { me: null, flash: null, pages: {} };

// Darstellung: dunkel ist der Standard, hell wählt jeder in Konto & Sicherheit. Gespeichert ist
// die Wahl am Benutzer; localStorage merkt sie nur, damit die Seite beim Laden nicht erst dunkel
// aufblitzt, bevor /me da ist.
const THEME_KEY = 'omega.theme';
function applyTheme(theme) {
  if (theme === 'light') document.documentElement.dataset.theme = 'light';
  else delete document.documentElement.dataset.theme;
  try { localStorage.setItem(THEME_KEY, theme === 'light' ? 'light' : 'dark'); } catch { /* nur Komfort */ }
}
try { if (localStorage.getItem(THEME_KEY) === 'light') document.documentElement.dataset.theme = 'light'; } catch { /* nur Komfort */ }

/** Element bauen: h('div', { class: 'x', onclick: f, style: { width: '5%' } }, kind1, 'Text', …) */
function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'style') Object.assign(el.style, v);
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'value') el.value = v;
    else if (k === 'checked' || k === 'selected' || k === 'disabled') el[k] = !!v;
    else el.setAttribute(k, v === true ? '' : v);
  }
  append(el, children);
  return el;
}

function append(el, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
}

const SVG = 'http://www.w3.org/2000/svg';
const ICONS = {
  overview: ['rect 2 2 5 5', 'rect 9 2 5 5', 'rect 2 9 5 5', 'rect 9 9 5 5'],
  keys: ['circle 5 11 3', 'path M7.2 8.8 13 3M11 5l2 2'],
  account: ['path M8 1.5 13.5 3.5v4c0 3.5-2.4 5.9-5.5 7-3.1-1.1-5.5-3.5-5.5-7v-4z'],
  groups: ['circle 6 5.5 2.5', 'path M1.5 14c.5-2.5 2.3-4 4.5-4s4 1.5 4.5 4M10.5 3.2a2.5 2.5 0 0 1 0 4.6M12 10.2c1.4.5 2.3 1.9 2.5 3.8'],
  status: ['rect 2 2.5 12 4.5', 'rect 2 9 12 4.5', 'path M4.5 4.75h.01M4.5 11.25h.01'],
  schedule: ['rect 2 3 12 11', 'path M2 6.5h12M5.5 1.5v3M10.5 1.5v3'],
  users: ['circle 8 5.5 3', 'path M2.5 14.5c.6-3 2.8-4.5 5.5-4.5s4.9 1.5 5.5 4.5'],
  audit: ['path M5 4h9M5 8h9M5 12h9M2 4h.01M2 8h.01M2 12h.01'],
  public: ['path M2 14h12M4 11V7M8 11V3M12 11V8'],
  menu: ['path M2 4h12M2 8h12M2 12h12'],
  lock: ['rect 3 7 10 7', 'path M5 7V5a3 3 0 0 1 6 0v2'],
  privacy: ['path M3.5 1.5h6l3 3v10h-9z', 'path M6 9.5l1.5 1.5L10.5 8'],
  usage: ['path M1.5 14.5h13M4 14.5V9M8 14.5V4M12 14.5V11'],
  uncensored: ['path M8 1.8 14.6 13.6H1.4z', 'path M8 6.2v3.6M8 11.7h.01'],
  apps: ['path M5 4.5 1.5 8 5 11.5M11 4.5 14.5 8 11 11.5M9.5 2.5l-3 11'],
  catalog: ['path M2 2.5h5.5L14 9l-5 5-6.5-6.5z', 'path M5.2 5.7h.01'],
  refresh: ['path M13.5 8a5.5 5.5 0 1 1-1.6-3.9M13.5 2v3.5H10'],
  info: ['circle 8 8 6.5', 'path M8 7.2v4M8 4.8h.01'],
  arrow: ['path M2.5 8h11M9.5 4l4 4-4 4'],
  // Modalitäten: Text, Bild, Video, Audio, Embedding, Relevanz
  'm.text': ['path M3 3.5h10M8 3.5v9.5M6 13h4'],
  'm.image': ['rect 2 3 12 10', 'circle 5.5 6.5 1.2', 'path M2.5 12 6 8.5l2.5 2.5 2-2 3 3'],
  'm.video': ['rect 1.5 4 9 8', 'path M10.5 7 14.5 5v6l-4-2'],
  'm.audio': ['path M2 8h.5M4.5 5.5v5M7 3v10M9.5 5v6M12 6.5v3M14 8h.01'],
  'm.embedding': ['path M5 2.5H3v11h2M11 2.5h2v11h-2', 'path M6.25 8h.01M8 8h.01M9.75 8h.01'],
  // Relevanz (Reranker): eine Rangliste, oben der längste Balken
  'm.score': ['path M2.5 4h11M2.5 8h7.5M2.5 12h4'],
};

function icon(name, size = 16) {
  const svg = document.createElementNS(SVG, 'svg');
  for (const [k, v] of Object.entries({ width: size, height: size, viewBox: '0 0 16 16', fill: 'none', stroke: 'currentColor',
    'stroke-width': '1.5', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' })) svg.setAttribute(k, v);
  for (const part of ICONS[name] || []) {
    const [kind, ...a] = part.split(' ');
    const el = document.createElementNS(SVG, kind);
    if (kind === 'rect') { el.setAttribute('x', a[0]); el.setAttribute('y', a[1]); el.setAttribute('width', a[2]); el.setAttribute('height', a[3]); el.setAttribute('rx', '1'); }
    if (kind === 'circle') { el.setAttribute('cx', a[0]); el.setAttribute('cy', a[1]); el.setAttribute('r', a[2]); }
    if (kind === 'path') el.setAttribute('d', a.join(' '));
    svg.append(el);
  }
  return svg;
}

let numberFormat = null;
const num = (n) => (numberFormat || (numberFormat = new Intl.NumberFormat(loc()))).format(n || 0);
/** Eine Dauer in Millisekunden, je nach Größe in ms, s oder min */
function millis(ms) {
  if (ms == null) return '–';
  if (ms < 1000) return Math.round(ms) + ' ms';
  if (ms < 60000) return (ms / 1000).toLocaleString(loc(), { maximumFractionDigits: 1 }) + ' s';
  const s = Math.round(ms / 1000);
  return Math.floor(s / 60) + ' min ' + (s % 60) + ' s';
}
function tokens(n) {
  n = n || 0;
  if (n >= 1e6) return (n / 1e6).toLocaleString(loc(), { maximumFractionDigits: 2 }) + ' M';
  if (n >= 1e4) return Math.round(n / 1e3).toLocaleString(loc()) + ' k';
  return num(n);
}
function mb(n) {
  if (n === null || n === undefined) return '–';
  return n >= 1024 ? (n / 1024).toLocaleString(loc(), { maximumFractionDigits: 1 }) + ' GB' : num(n) + ' MB';
}
function when(ts) {
  if (!ts) return '–';
  return new Date(ts * 1000).toLocaleString(loc(), { day: '2-digit', month: '2-digit', year: 'numeric', hour: '2-digit', minute: '2-digit' });
}
function clock(ts) {
  return new Date(ts * 1000).toLocaleTimeString(loc(), { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}
const tok = (c) => (c ? c.prompt_tokens + c.completion_tokens : 0);
const ROLE = labels('role', ['user', 'lecturer', 'admin']);
const ENGINE = { ollama: 'Ollama', llamacpp: 'llama.cpp', vllm: 'vLLM' };
const PERIOD = labels('period', ['hour', 'day', 'week', 'month', 'total']);
const role = () => (state.me && state.me.user ? state.me.user.role : null);
const atLeast = (r) => ({ user: 1, lecturer: 2, admin: 3 }[role()] || 0) >= ({ user: 1, lecturer: 2, admin: 3 }[r]);

// Uncensored: Was die angemeldete Person davon sieht und darf, steht in /me.
const uncensoredInfo = () => (state.me && state.me.uncensored) || { sees: false, may_grant: false, models: [], notice: '' };
/** Ob ein Modell (engine/modell) uncensored ist; bekannt nur, wer die uncensored Modelle sieht */
const uncensoredModel = (id) => uncensoredInfo().models.includes(id);
/** Das dunkelrote Label hinter allem, was uncensored ist */
const uncTag = (on) => (on ? [' ', h('span', { class: 'chip uncensored', title: t('unc.tag_title') }, t('unc.tag'))] : null);

// Was ein Modell als Eingabe versteht und was es erzeugt, in fester Reihenfolge; die Namen
// stehen in der Sprachdatei unter mod.<Modalität>
const INPUTS = ['text', 'image', 'video', 'audio'];
const OUTPUTS = ['text', 'embedding', 'score', 'image', 'audio'];
const modName = (m) => t('mod.' + m);

/** Icon einer Modalität; `on` false zeigt, was das Modell nicht kann */
function modIcon(m, on = true) {
  return h('span', { class: on ? 'mod' : 'mod off', title: modName(m), 'aria-hidden': 'true' }, icon('m.' + m, 14));
}

/** Eingabe → Ausgabe als Icons, nur was das Modell kann; „?“, solange es unbekannt ist */
function modalityIcons(m) {
  const known = m.input && m.input.length > 0;
  const label = known
    ? t('mod.summary', { input: m.input.map(modName).join(', '), output: m.output.map(modName).join(', ') })
    : t('mod.unknown');
  const unknown = () => h('span', { class: 'mod unknown', 'aria-hidden': 'true' }, '?');
  return h('span', { class: 'mio', title: label },
    h('span', { class: 'sr-only' }, label),
    known ? m.input.map((x) => modIcon(x)) : unknown(),
    h('span', { class: 'mio-arrow', 'aria-hidden': 'true' }, icon('arrow', 14)),
    known ? m.output.map((x) => modIcon(x)) : unknown());
}

// Filter der Modellliste unter „Endpunkte“: Kürzel und ob ein Modell passt
const MODEL_FILTERS = [
  ['all', () => true],
  ['text', (m) => m.output.includes('text')],
  ['image', (m) => m.input.includes('image')],
  ['audio', (m) => m.input.includes('audio')],
  ['video', (m) => m.input.includes('video')],
  ['embedding', (m) => m.output.includes('embedding')],
  ['score', (m) => m.output.includes('score')],
];

// ---------- Seiten ----------

// Lange Listen erscheinen seitenweise. Die Seite merkt sich state.pages je Liste, so bleibt sie
// nach einer Aktion erhalten, die die ganze Seite neu aufbaut.
const PAGE_SIZE = 50;

/** Blätterleiste: Zurück, Beschriftung, Weiter. `turn(-1 | 1)` blättert. */
function pagerBar(nav, prev, next, label, turn) {
  nav.replaceChildren(
    h('button', { class: 'btn small', type: 'button', disabled: !prev, onclick: () => turn(-1) }, '‹ ' + t('pager.prev')),
    h('span', { class: 'muted', 'aria-live': 'polite' }, label),
    h('button', { class: 'btn small', type: 'button', disabled: !next, onclick: () => turn(1) }, t('pager.next') + ' ›'));
}

/** Nach dem Blättern den Anfang der Liste zeigen, wenn er oben aus dem Bild ist */
function scrollToList(nav) {
  const card = nav.closest('.card') || nav;
  if (card.getBoundingClientRect().top < 0) card.scrollIntoView({ block: 'start' });
}

/** Seiten für eine Liste im Browser. `key` benennt die Liste, `draw(teil)` zeigt die Einträge
 *  einer Seite. set(liste, vonVorn) gibt die (gefilterten) Einträge; mit vonVorn beginnt sie
 *  wieder auf der ersten Seite, sonst gilt die gemerkte, höchstens die letzte. */
function pager(key, draw, size = PAGE_SIZE) {
  const nav = h('nav', { class: 'pager', 'aria-label': t('pager.label') });
  let items = [];
  function show(scroll) {
    const pages = Math.max(1, Math.ceil(items.length / size));
    const page = Math.min(Math.max(state.pages[key] || 0, 0), pages - 1);
    state.pages[key] = page;
    draw(items.slice(page * size, (page + 1) * size));
    nav.hidden = pages < 2;
    pagerBar(nav, page > 0, page < pages - 1, t('pager.page', { page: num(page + 1), pages: num(pages) }),
      (d) => { state.pages[key] = page + d; show(true); });
    if (scroll) scrollToList(nav);
  }
  return { nav, set(list, fromStart) { items = list; if (fromStart) state.pages[key] = 0; show(false); } };
}

/** Tabellenkörper mit Seiten für eine feste Liste: [tbody, Blätterleiste] */
function pagedRows(key, items, row, size) {
  const body = h('tbody', {});
  const p = pager(key, (part) => body.replaceChildren(...part.map(row)), size);
  p.set(items);
  return [body, p.nav];
}

/** Tabelle in table-wrap mit Kopfzeile und Seiten darunter */
function pagedTable(key, items, headRow, row, size) {
  const [body, nav] = pagedRows(key, items, row, size);
  return [h('div', { class: 'table-wrap' }, h('table', {}, h('thead', {}, headRow), body)), nav];
}

// ---------- Verbindung zur API ----------

class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

async function api(method, path, body, quiet) {
  const res = await fetch('/omega/api' + path, {
    method,
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json', 'X-Omega-CSRF': '1', 'Accept-Language': I18N.lang || installLang },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await res.text();
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = text; }
  if (!res.ok) {
    const message = (data && data.error) || res.statusText || t('common.error');
    if (res.status === 401 && !quiet && path !== '/login') { state.me = null; go('login'); }
    throw new ApiError(res.status, message);
  }
  return data;
}

/** Aktion mit Rückmeldung oben auf der Seite; lädt danach die Seite neu. */
async function act(fn, ok) {
  try {
    const result = await fn();
    if (ok) state.flash = { kind: 'ok', text: typeof ok === 'function' ? ok(result) : ok };
    await render();
    return result;
  } catch (e) {
    state.flash = { kind: 'error', text: e.message };
    await render();
    return null;
  }
}

function formData(form) {
  const data = {};
  for (const el of form.elements) {
    if (!el.name) continue;
    if (el.type === 'checkbox') data[el.name] = el.checked;
    else data[el.name] = el.value.trim();
  }
  return data;
}
const optional = (v) => (v === '' || v === undefined ? undefined : v);
const optNum = (v) => (v === '' || v === undefined ? undefined : Number(v));
const list = (v) => (v ? v.split(/[\s,;]+/).filter(Boolean) : []);

/** Vorschläge aus dem Verzeichnis (LDAP) für ein Eingabefeld; onPick erhält die gewählte Person */
function directorySuggest(input, onPick) {
  if (!state.me || !state.me.directory) return null;
  const options = h('datalist', { id: input.id + '-dir' });
  input.setAttribute('list', options.id);
  input.setAttribute('autocomplete', 'off');
  let found = [];
  let timer;
  let seq = 0;
  input.addEventListener('input', () => {
    const q = input.value.trim();
    const hit = found.find((p) => p.username === q);
    if (hit) { onPick(hit); return; }
    clearTimeout(timer);
    if (q.length < 2) { options.replaceChildren(); return; }
    timer = setTimeout(async () => {
      const mine = ++seq;
      let people = [];
      try { people = await api('GET', '/directory?q=' + encodeURIComponent(q), undefined, true); } catch { /* dann eben ohne Vorschläge */ }
      if (mine !== seq) return;
      found = people;
      options.replaceChildren(...people.map((p) => h('option', { value: p.username }, [p.name, p.email].filter(Boolean).join(' · '))));
    }, 250);
  });
  return options;
}

/** Suchfeld, das gewählte Personen an ein Feld mit Benutzernamen anhängt */
function directoryAdder(id, target, separator) {
  const input = h('input', { id, type: 'search', class: 'field', placeholder: t('dir.placeholder') });
  const options = directorySuggest(input, (p) => {
    const names = list(target.value);
    if (!names.includes(p.username)) target.value = names.concat(p.username).join(separator);
    input.value = '';
    options.replaceChildren();
    input.focus();
  });
  if (!options) return null;
  return h('div', { class: 'field-group' }, h('label', { for: id }, t('dir.search')), input, options);
}

// ---------- Navigation ----------

// Kürzel der API, Beschriftung (über get, damit sie der Sprache folgt), englisches Kürzel
const WEEKDAYS = [['mo', 'Mon'], ['di', 'Tue'], ['mi', 'Wed'], ['do', 'Thu'], ['fr', 'Fri'], ['sa', 'Sat'], ['so', 'Sun']]
  .map(([code, en]) => Object.defineProperty([code, null, en], 1, { get: () => t('weekday.' + code) }));

/** Umschalter wie in den Mockups: eine Auswahl aus wenigen Möglichkeiten */
function segmented(name, options, value, onchange) {
  const wrap = h('div', { class: 'segmented', role: 'radiogroup' });
  for (const [v, label] of options) {
    const input = h('input', { type: 'radio', name, value: v, checked: v === value, onchange: () => { update(); if (onchange) onchange(v); } });
    wrap.append(h('label', { class: 'seg' }, input, label));
  }
  function update() { for (const l of wrap.children) l.classList.toggle('on', l.firstChild.checked); }
  update();
  return wrap;
}

/** Wochentage zum Anklicken, vorausgewählt `selected` (Kürzel); liefert die Auswahl als "mo,mi" */
function dayToggles(id, selected = []) {
  const wrap = h('div', { class: 'days', id, role: 'group', 'aria-label': t('weekday.group') });
  for (const [code, label] of WEEKDAYS) {
    const b = h('button', { type: 'button', class: 'day', 'aria-pressed': String(selected.includes(code)), 'data-day': code,
      onclick: () => b.setAttribute('aria-pressed', b.getAttribute('aria-pressed') === 'true' ? 'false' : 'true') }, label);
    wrap.append(b);
  }
  wrap.value = () => [...wrap.querySelectorAll('[aria-pressed=true]')].map((b) => b.dataset.day).join(',');
  return wrap;
}

/** Modellauswahl, gruppiert nach Schnittstelle; `multiple` für Kontingente und Zeitfenster */
function modelPicker(models, name, multiple) {
  const wrap = h('div', { class: 'model-picker' });
  for (const engine of ['ollama', 'llamacpp', 'vllm']) {
    const of = models.filter((m) => m.engine === engine);
    if (!of.length) continue;
    wrap.append(h('fieldset', {}, h('legend', {}, h('span', { class: 'chip ' + engine }, ENGINE[engine]), ' ', h('span', { class: 'mono muted' }, endpointPath(engine))),
      of.map((m) => h('label', { class: 'check' },
        h('input', { type: multiple ? 'checkbox' : 'radio', name, value: m.id }),
        h('span', { class: 'mono' }, m.model, uncTag(m.uncensored)), h('span', { class: 'hint' }, m.nodes.join(', ')), h('span', { class: 'hint mono size', title: sizeTip(m) }, modelSize(m))))));
  }
  if (!wrap.children.length) wrap.append(h('p', { class: 'empty' }, t('models.none')));
  return wrap;
}

/** Erwarteter Speicher eines Modells aus /models; unterscheiden sich die Rechner, als Spanne */
function modelSize(m) {
  const values = Object.values(m.mb || {});
  if (!values.length) return '';
  const lo = Math.min(...values), hi = Math.max(...values);
  return '≈ ' + (lo === hi ? mb(lo) : mb(lo) + '–' + mb(hi));
}

function sizeTip(m) {
  return t('models.size_tip') + ' ' + Object.entries(m.mb || {}).map(([n, v]) => n + ' ' + mb(v)).join(', ');
}

function endpointPath(engine) {
  return { all: '/openai-api/v1', ollama: '/ollama', llamacpp: '/llamacpp/v1', vllm: '/vllm/v1' }[engine];
}

function checkedValues(root, name) {
  return [...root.querySelectorAll('input[name="' + name + '"]:checked')].map((i) => i.value);
}

/** "2026-11-24T08:00" aus einem Datums-/Zeitfeld → "2026-11-24 08:00" für die API */
const apiTime = (v) => (v ? v.replace('T', ' ') : undefined);
/** Ein Enddatum gilt einschließlich: die API bekommt den Beginn des Folgetags. */
/** Der letzte Tag, an dem ein heute angelegtes Kontingent noch gelten darf: heute in
 * `months` Monaten. Ohne Löschfrist gibt es keine Höchstdauer (undefined). */
function latestQuotaDay(months) {
  if (!months) return undefined;
  const d = new Date();
  const last = new Date(d.getFullYear(), d.getMonth() + months, d.getDate());
  return last.getFullYear() + '-' + String(last.getMonth() + 1).padStart(2, '0') + '-' + String(last.getDate()).padStart(2, '0');
}

function dayAfter(date) {
  if (!date) return undefined;
  const [y, m, d] = date.split('-').map(Number);
  const next = new Date(y, m - 1, d + 1);
  return next.getFullYear() + '-' + String(next.getMonth() + 1).padStart(2, '0') + '-' + String(next.getDate()).padStart(2, '0');
}

function route() {
  const hash = location.hash.replace(/^#\/?/, '');
  const [page, ...rest] = hash.split('/');
  return { page: page || '', arg: rest.map(decodeURIComponent).join('/') };
}
function go(page) { location.hash = '#/' + page; }
window.addEventListener('hashchange', () => render());

// Ziel nach der Anmeldung: Wer ohne Sitzung eine Seite aufruft, etwa über einen Link aus einer
// Mail, landet nach dem Login wieder dort. In localStorage, weil der Link einer Anmeldemail in
// einem neuen Tab aufgeht; nach einer halben Stunde gilt das Ziel nicht mehr.
const TARGET_KEY = 'omega.target';
function rememberTarget() {
  const { page } = route();
  if (!page || !(page in PAGES) || page === 'public') return;
  try { localStorage.setItem(TARGET_KEY, JSON.stringify({ hash: location.hash, at: Date.now() })); } catch { /* nur Komfort */ }
}
function takeTarget() {
  let saved = null;
  try {
    saved = JSON.parse(localStorage.getItem(TARGET_KEY));
    localStorage.removeItem(TARGET_KEY);
  } catch { return null; }
  if (!saved || typeof saved.hash !== 'string' || Date.now() - saved.at > 30 * 60 * 1000) return null;
  // Nur Seiten dieser Oberfläche
  const page = saved.hash.replace(/^#\/?/, '').split('/')[0];
  return page && page in PAGES && page !== 'public' ? saved.hash : null;
}
/** Nach der Anmeldung zur gemerkten Seite, sonst zur Übersicht. Bei der Registrierung bleibt
 *  das Ziel für danach liegen. */
function afterLogin() {
  // Auf der Anmeldeseite gewählt und noch keine eigene Sprache: die Wahl gilt fürs Konto
  const picked = state.pickedLanguage;
  state.pickedLanguage = null;
  if (picked && state.me && state.me.user && !state.me.language_setting && picked !== state.me.install_language) {
    api('PUT', '/me/language', { language: picked }, true).then((r) => {
      state.me.language = r.language;
      state.me.language_setting = r.language_setting;
    }).catch(() => { /* dann eben die der Installation */ });
    state.me.language = picked;
  }
  const target = state.me && !state.me.enrolling ? takeTarget() : null;
  if (target) location.hash = target;
  else go('');
  render();
}

// Titel und Bereich stehen in der Sprachdatei unter page.<Seite> und section.<Bereich>
const page = (key, def) => ({
  ...def,
  get title() { return def.icon ? t('page.' + (key || 'overview')) : undefined; },
  get section() { return def.section ? t('section.' + def.section) : undefined; },
});
const PAGES = {
  '': page('', { icon: 'overview', render: overview, section: 'personal' }),
  keys: page('keys', { icon: 'keys', render: keysPage, section: 'personal' }),
  apps: page('apps', { icon: 'apps', render: appsPage, section: 'personal' }),
  account: page('account', { icon: 'account', render: accountPage, section: 'personal' }),
  groups: page('groups', { icon: 'groups', render: groupsPage, section: 'teaching', role: 'lecturer' }),
  groupkeys: page('groupkeys', { icon: 'keys', render: () => keysAdminPage('lecturer'), section: 'teaching', role: 'lecturer' }),
  group: { render: groupPage, parent: 'groups', role: 'lecturer' },
  quota: { render: quotaPage, parent: 'groups' },
  status: page('status', { icon: 'status', render: statusPage, section: 'admin', role: 'admin' }),
  catalog: page('catalog', { icon: 'catalog', render: catalogPage, section: 'admin', role: 'admin' }),
  uncensored: page('uncensored', { icon: 'uncensored', render: uncensoredPage, section: 'admin', role: 'admin' }),
  schedule: page('schedule', { icon: 'schedule', render: schedulePage, section: 'admin', role: 'admin' }),
  users: page('users', { icon: 'users', render: usersPage, section: 'admin', role: 'admin' }),
  allkeys: page('allkeys', { icon: 'keys', render: () => keysAdminPage('admin'), section: 'admin', role: 'admin' }),
  allgroups: page('allgroups', { icon: 'groups', render: allGroupsPage, section: 'admin', role: 'admin' }),
  audit: page('audit', { icon: 'audit', render: auditPage, section: 'admin', role: 'admin' }),
  usage: page('usage', { icon: 'usage', render: usagePage, section: 'admin', role: 'admin' }),
  gdpr: page('gdpr', { icon: 'privacy', render: gdprPage, section: 'admin', role: 'admin' }),
  public: page('public', { icon: 'public', render: publicPage, section: 'admin', open: true }),
};

function initials(name) {
  return name.split(/[^a-zA-Z]/).filter(Boolean).map((p) => p[0]).join('').slice(0, 2).toUpperCase() || name.slice(0, 2).toUpperCase();
}

function shell(current, content) {
  const nav = h('nav', { class: 'nav', 'aria-label': t('nav.main') });
  let section = null;
  for (const [key, p] of Object.entries(PAGES)) {
    if (!p.title || (p.role && !atLeast(p.role))) continue;
    // Ohne Administration hängt das öffentliche Dashboard am letzten Bereich.
    const sec = key === 'public' && !atLeast('admin') ? section : p.section;
    if (sec !== section) { nav.append(h('span', { class: 'cap' }, sec)); section = sec; }
    const on = current === key || PAGES[current] && PAGES[current].parent === key;
    nav.append(h('a', { href: '#/' + key, class: on ? 'on' : null, 'aria-current': on ? 'page' : null }, icon(p.icon), p.title));
  }
  const user = state.me.user;
  const side = h('aside', { class: 'side' },
    h('div', { class: 'brand' },
      h('div', { class: 'brand' }, h('div', { class: 'logo' }, 'Ω'), h('div', { class: 'brand-name' }, h('b', {}, 'Omega AI Proxy'), state.me.subtitle ? h('span', {}, state.me.subtitle) : null)),
      h('button', { class: 'btn icon small menu-toggle', type: 'button', 'aria-label': t('nav.menu'), onclick: () => side.classList.toggle('open') }, icon('menu'))),
    nav,
    h('div', { class: 'me' },
      h('div', { class: 'avatar' }, initials(user.username)),
      h('div', { class: 'me-name' }, h('b', {}, user.username), h('span', {}, ROLE[user.role])),
      h('button', { class: 'btn small', type: 'button', onclick: logout }, t('nav.logout'))));
  nav.addEventListener('click', () => side.classList.remove('open'));
  return h('div', { class: 'shell' }, side, h('main', { class: 'main' }, flash(), content));
}

function flash() {
  if (!state.flash) return null;
  const { kind, text } = state.flash;
  state.flash = null;
  return h('div', { class: 'notice ' + kind, role: kind === 'error' ? 'alert' : 'status' }, text);
}

function head(section, title, sub, ...actions) {
  return h('header', { class: 'page-head' },
    h('div', {}, h('div', { class: 'cap' }, section), h('h1', {}, title), sub ? h('p', {}, sub) : null),
    actions.length ? h('div', { class: 'actions' }, actions) : null);
}

async function render() {
  closeOverlays();
  const { page, arg } = route();
  const def = PAGES[page] || PAGES[''];
  // Link aus der Anmeldemail: das Token steht hinter #, der Server sieht es erst hier
  if (page === 'magic' && arg) return magicLogin(arg);
  // Link aus der Bestätigungsmail einer Registrierung, ebenso hinter #
  if (page === 'confirm' && arg) return confirmRegistration(arg);
  if (!state.me) {
    try { state.me = await api('GET', '/me', undefined, true); } catch { state.me = null; }
  }
  if (state.me) applyTheme(state.me.theme);
  const asked = I18N.lang;
  await useLanguage(state.me && state.me.language ? state.me.language : rememberedLanguage() || installLang);
  // Texte vom Server in /me (etwa der Hinweis zu uncensored) kamen in der bisherigen Sprache
  if (state.me && I18N.lang !== asked) {
    try { state.me = await api('GET', '/me', undefined, true); } catch { /* dann bleibt der alte Stand */ }
  }
  if (!state.me) {
    // Ohne Anmeldung gibt es nur das öffentliche Dashboard und die Anmeldung.
    if (page === 'public') {
      app.replaceChildren(h('main', { class: 'main' }, await publicPage(arg)));
      return;
    }
    if (page === 'register') return renderLogin('register');
    rememberTarget();
    return renderLogin('login');
  }
  if (state.me.enrolling) {
    // Registrierung: erst die Anmeldung einrichten, sonst geht nichts
    app.replaceChildren(h('main', { class: 'main enroll' }, flash(), await enrollPage()));
    document.title = t('enroll.doc_title') + ' · Omega AI Proxy';
    return;
  }
  if (page === 'login' || page === 'register') return go('');
  if (def.role && !atLeast(def.role)) return go('');
  let content;
  try {
    content = await def.render(arg);
  } catch (e) {
    content = h('div', { class: 'notice error', role: 'alert' }, e.message);
  }
  app.replaceChildren(shell(page in PAGES ? page : '', content));
  document.title = (def.title || 'Omega AI Proxy') + ' · Omega AI Proxy';
}

async function logout() {
  try { await api('POST', '/logout'); } catch { /* abgemeldet ist abgemeldet */ }
  state.me = null;
  go('login');
  render();
}

// ---------- Anmeldung ----------

// Passkeys: Die Optionen vom Server und die Antworten des Browsers sind JSON mit base64url.
const b64u = {
  enc(buf) {
    let bin = '';
    for (const b of new Uint8Array(buf)) bin += String.fromCharCode(b);
    return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  },
  dec(s) {
    const bin = atob(s.replace(/-/g, '+').replace(/_/g, '/'));
    return Uint8Array.from(bin, (c) => c.charCodeAt(0));
  },
};
const passkeysSupported = () => !!(window.PublicKeyCredential && navigator.credentials);

async function createPasskey(options) {
  const p = options.publicKey;
  const credential = await navigator.credentials.create({ publicKey: {
    ...p,
    challenge: b64u.dec(p.challenge),
    user: { ...p.user, id: b64u.dec(p.user.id) },
    excludeCredentials: (p.excludeCredentials || []).map((c) => ({ ...c, id: b64u.dec(c.id) })),
  } });
  const r = credential.response;
  return {
    id: credential.id, rawId: b64u.enc(credential.rawId), type: credential.type,
    response: { attestationObject: b64u.enc(r.attestationObject), clientDataJSON: b64u.enc(r.clientDataJSON), transports: r.getTransports ? r.getTransports() : undefined },
    extensions: credential.getClientExtensionResults(),
  };
}

async function usePasskey(options) {
  const p = options.publicKey;
  const credential = await navigator.credentials.get({ publicKey: {
    ...p,
    challenge: b64u.dec(p.challenge),
    allowCredentials: (p.allowCredentials || []).map((c) => ({ ...c, id: b64u.dec(c.id) })),
  } });
  const r = credential.response;
  return {
    id: credential.id, rawId: b64u.enc(credential.rawId), type: credential.type,
    response: { authenticatorData: b64u.enc(r.authenticatorData), clientDataJSON: b64u.enc(r.clientDataJSON), signature: b64u.enc(r.signature), userHandle: r.userHandle ? b64u.enc(r.userHandle) : null },
    extensions: credential.getClientExtensionResults(),
  };
}

/** Meldung, wenn der Browser den Passkey-Dialog abbricht oder ablehnt */
function passkeyError(err) {
  if (err && err.name === 'NotAllowedError') return t('passkey.aborted');
  if (err && err.name === 'InvalidStateError') return t('passkey.exists');
  return err.message;
}

/** Anmeldung mit dem Link aus der Mail; danach weiter zur Übersicht bzw. Registrierung */
async function magicLogin(token) {
  // Das Token sofort aus der Adresse und dem Verlauf nehmen
  history.replaceState(null, '', location.pathname + '#/');
  // Ist schon jemand angemeldet, nicht stillschweigend ersetzen: ein fremder Link meldete sonst
  // im Konto eines anderen an
  let before = null;
  try { before = await api('GET', '/me', undefined, true); } catch { /* niemand angemeldet */ }
  const name = before && before.user ? before.user.username : null;
  if (name && !confirm(t('magic.switch_confirm', { name }))) {
    state.me = before;
    return render();
  }
  try {
    await api('POST', '/login/magic/finish', { token }, true);
    state.me = await api('GET', '/me');
    if (name && state.me.user && state.me.user.username !== name) {
      state.flash = { kind: 'ok', text: t('magic.signed_in_as', { name: state.me.user.username }) };
    }
  } catch (err) {
    state.me = null;
    state.loginError = err.message;
    return render();
  }
  afterLogin();
}

/** Sprachwahl vor der Anmeldung; gilt nur in diesem Browser, bis man angemeldet ist */
function languagePicker(languages) {
  if (!languages || languages.length < 2) return null;
  return h('div', { class: 'field-group lang-pick' },
    h('label', { for: 'login-lang' }, t('lang.label')),
    h('select', { id: 'login-lang', class: 'field', onchange: async (e) => { state.pickedLanguage = e.target.value; await useLanguage(e.target.value); render(); } },
      languages.map((l) => h('option', { value: l.code, selected: l.code === I18N.lang, lang: l.code }, l.name))));
}

const LOGIN_KEY = 'omega.login';
function rememberedLogin() {
  try { return JSON.parse(localStorage.getItem(LOGIN_KEY)) || {}; } catch { return {}; }
}

/** Registrierung mit dem Link aus der Bestätigungsmail abschließen; danach angemeldet */
/** Link aus der Bestätigungsmail: Das Passwort aus der Registrierung schließt sie ab. So
 *  übernimmt niemand ein Konto, dessen Registrierung jemand anderes angestoßen hat. */
async function confirmRegistration(token) {
  history.replaceState(null, '', location.pathname + '#/');
  return renderLogin('confirm', token);
}

/** Formular zum Abschließen der Registrierung mit dem Link aus der Mail */
function confirmForm(token) {
  const pw = h('input', { id: 'confirm-pw', name: 'password', type: 'password', class: 'field', autocomplete: 'current-password', required: true, autofocus: true });
  const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
  const submit = h('button', { class: 'btn primary wide', type: 'submit' }, t('register.confirm_submit'));
  return h('form', {
    onsubmit: async (e) => {
      e.preventDefault();
      submit.disabled = true;
      try {
        await api('POST', '/login/confirm', { token, password: pw.value }, true);
        state.me = await api('GET', '/me');
        afterLogin();
      } catch (err) {
        error.textContent = err.message;
        error.hidden = false;
        pw.value = '';
      } finally {
        submit.disabled = false;
      }
    },
  },
  h('div', { class: 'field-group' }, h('label', { for: 'confirm-pw' }, t('login.password')), pw),
  error,
  submit);
}

/** Anmeldeseite; `mode` ist 'login', 'register' (lokale Registrierung) oder 'confirm' (Link
 *  aus der Bestätigungsmail, `token` aus dem Link) */
async function renderLogin(mode, token) {
  let info = { methods: ['passkey', 'totp'], registration: 'none', min_password_length: 10, totp_password: true };
  try { info = await api('GET', '/login', undefined, true); } catch { /* dann mit den Standardwerten */ }
  const allows = (m) => info.methods.includes(m);
  const ldap = info.registration === 'ldap';
  const local = info.registration === 'local';
  if (mode === 'register' && !local) mode = 'login';
  const secondFactor = allows('passkey') || allows('totp');
  // Das Passwort meldet an (password) oder dient bei der ersten Anmeldung dazu, Passkey oder App
  // einzurichten
  const withPassword = allows('password') || secondFactor;
  const passwordLabel = allows('password') ? t('login.way_password') : ldap ? t('login.register') : t('login.way_first');
  const remembered = rememberedLogin();
  const ways = [];
  if (allows('passkey')) ways.push(['passkey', t('login.way_passkey')]);
  if (allows('totp')) ways.push(['code', t('login.way_code')]);
  if (allows('magic_link')) ways.push(['mail', t('login.way_mail')]);
  if (withPassword) ways.push(['password', passwordLabel]);
  const fallback = ways.some(([w]) => w === 'passkey') && passkeysSupported() ? 'passkey'
    : (ways.find(([w]) => w !== 'passkey') || ways[0])[0];
  let way = ways.some(([w]) => w === remembered.way) ? remembered.way : fallback;
  let before = way;

  const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
  // etwa ein abgelaufener Link aus der Mail
  const initialError = state.loginError;
  state.loginError = null;
  const sent = h('div', { class: 'notice ok', role: 'status', hidden: true });
  const username = h('input', { id: 'user', name: 'username', class: 'field mono', autocomplete: 'username webauthn', required: true, autofocus: !remembered.username, value: remembered.username || '' });
  const code = h('input', { id: 'code', name: 'code', class: 'field mono', inputmode: 'numeric', autocomplete: 'one-time-code', pattern: '[0-9 ]{6,7}', maxlength: 7, placeholder: '123456', autofocus: !!remembered.username && way === 'code' && !info.totp_password });
  const password = h('input', { id: 'password', name: 'password', type: 'password', class: 'field', autocomplete: 'current-password', autofocus: !!remembered.username && way === 'code' && info.totp_password });
  const codeLabel = h('label', { for: 'code' });
  const codeGroup = h('div', { class: 'field-group' }, codeLabel, code);
  const recoveryLink = h('a', { href: '#', class: 'hint', onclick: (e) => {
    e.preventDefault();
    if (way === 'recovery') way = before;
    else { before = way; way = 'recovery'; }
    for (const r of form.querySelectorAll('input[name="login-way"]')) r.checked = r.value === way;
    show();
    (way === 'recovery' || (way === 'code' && !info.totp_password) ? code : way === 'code' ? password : username).focus();
  } });
  const passwordGroup = h('div', { class: 'field-group' }, h('label', { for: 'password' }, ldap ? t('login.password_dir') : t('login.password')), password);
  const submit = h('button', { class: 'btn primary wide', type: 'submit' });
  const hint = h('span', { class: 'hint' });
  const firstOnly = !allows('password');

  function show() {
    const recovery = way === 'recovery';
    codeGroup.hidden = way !== 'code' && !recovery;
    // Mit der App gehört das Passwort dazu: der Code allein ließe sich über viele Konten erraten
    const withCode = way === 'code' && info.totp_password;
    passwordGroup.hidden = way !== 'password' && !withCode;
    code.required = way === 'code' || recovery;
    password.required = way === 'password' || withCode;
    codeLabel.textContent = recovery ? t('login.recovery_code') : t('login.totp_code');
    code.placeholder = recovery ? 'ABCD-EFGH-JKLM' : '123456';
    code.inputMode = recovery ? 'text' : 'numeric';
    code.maxLength = recovery ? 20 : 7;
    code.pattern = recovery ? '.*' : '[0-9 ]{6,7}';
    code.autocomplete = recovery ? 'off' : 'one-time-code';
    recoveryLink.textContent = recovery ? t('common.back') : t('login.lost_device');
    recoveryLink.hidden = !secondFactor || !(way === 'code' || way === 'passkey' || recovery);
    submit.textContent = way === 'passkey' ? t('login.with_passkey') : way === 'mail' ? t('login.send_link') : way === 'password' && ldap && firstOnly ? t('login.register') : t('login.submit');
    const later = t('login.later.' + (allows('passkey') && allows('totp') ? 'both' : allows('passkey') ? 'passkey' : 'totp'));
    hint.textContent = way === 'mail'
      ? t('login.hint_mail_base') + (local ? ' ' + t('login.hint_mail_local') : ldap && firstOnly ? ' ' + t('login.hint_mail_ldap') : '')
      : way === 'password'
      ? (!firstOnly ? (ldap ? t('login.hint_password_dir') : t('login.hint_password_only'))
        : ldap ? t('login.hint_first_ldap', { later }) : t('login.hint_first_local', { later }))
      : way === 'passkey' ? (passkeysSupported() ? t('login.hint_passkey') : t('login.hint_no_passkey'))
        : recovery ? t('login.hint_recovery')
          : t(info.totp_password ? 'login.hint_code_password' : 'login.hint_code');
    error.hidden = true;
    sent.hidden = true;
  }

  const form = h('form', {
    onsubmit: async (e) => {
      e.preventDefault();
      const name = username.value.trim();
      submit.disabled = true;
      try {
        if (way === 'mail') {
          await api('POST', '/login/magic', { username: name });
          try { localStorage.setItem(LOGIN_KEY, JSON.stringify({ username: name, way })); } catch { /* nur Komfort */ }
          error.hidden = true;
          sent.textContent = t('login.link_sent', { name });
          sent.hidden = false;
          return;
        }
        if (way === 'passkey') {
          const start = await api('POST', '/login/passkey/start', { username: name });
          await api('POST', '/login/passkey/finish', { id: start.id, credential: await usePasskey(start.options) });
        } else if (way === 'code') {
          await api('POST', '/login/totp', { username: name, password: info.totp_password ? password.value : '', code: code.value });
        } else if (way === 'recovery') {
          await api('POST', '/login/recovery', { username: name, code: code.value });
        } else {
          await api('POST', '/login', { username: name, password: password.value });
        }
        // Dient das Passwort nur der ersten Anmeldung, meldet man sich künftig anders an
        const next = way === 'password' && firstOnly ? (allows('passkey') && passkeysSupported() ? 'passkey' : allows('totp') ? 'code' : fallback)
          : way === 'recovery' ? before : way;
        try { localStorage.setItem(LOGIN_KEY, JSON.stringify({ username: name, way: next })); } catch { /* nur Komfort */ }
        state.me = await api('GET', '/me');
        afterLogin();
      } catch (err) {
        error.textContent = passkeyError(err);
        error.hidden = false;
        code.value = '';
      } finally {
        submit.disabled = false;
      }
    },
  },
  h('div', { class: 'field-group' }, h('label', { for: 'user' }, t('login.username')), username),
  ways.length > 1 ? h('div', { class: 'field-group' }, h('span', { class: 'label' }, t('login.with')),
    segmented('login-way', ways, way, (v) => { way = v; before = v; show(); ((v === 'code' && info.totp_password) || v === 'password' ? password : v === 'code' ? code : username).focus(); })) : null,
  passwordGroup, codeGroup, recoveryLink,
  error, sent,
  submit,
  hint,
  local ? h('p', { class: 'hint' }, tx('login.no_account', { link: h('a', { href: '#/register' }, t('login.register')) })) : null);
  show();
  if (initialError) { error.textContent = initialError; error.hidden = false; }

  const box = mode === 'confirm'
    ? [h('div', {}, h('h1', {}, t('register.confirm_title')), h('p', { class: 'muted' }, t('register.confirm_lead'))), confirmForm(token)]
    : mode === 'register'
    ? [h('div', {}, h('h1', {}, t('login.register')), h('p', { class: 'muted' }, t('register.lead'))), registerForm(info)]
    : [h('div', {}, h('h1', {}, t('login.title')), h('p', { class: 'muted' }, ldap ? t('login.lead_dir') : t('login.lead_local'))), form];

  // Auslastung und Zeitplan lassen sich hier umschalten, ohne die Adresse zu verlassen
  const pubBox = h('section', { class: 'login-public' }, h('p', { class: 'muted' }, t('public.loading')));
  const showPublic = async () => {
    try {
      const view = state.publicView === 'kalender' || state.publicView === 'nutzung' ? state.publicView : 'auslastung';
      pubBox.replaceChildren(await publicBoard(view,
        (v) => { state.publicView = v; showPublic(); }));
    } catch {
      pubBox.replaceChildren(h('p', { class: 'muted' }, t('public.unavailable')));
    }
  };
  showPublic();
  app.replaceChildren(h('div', { class: 'login' },
    h('section', { class: 'login-panel' },
      h('div', { class: 'login-box' },
        h('div', { class: 'brand' }, h('div', { class: 'logo big' }, 'Ω'),
          h('div', { class: 'brand-name' }, h('b', {}, 'Omega AI Proxy'), info.subtitle ? h('span', {}, info.subtitle) : null)),
        box,
        h('p', { class: 'privacy' }, icon('lock'), t('login.privacy')),
        languagePicker(info.languages))),
    pubBox));
  document.title = (mode === 'confirm' ? t('register.confirm_title') : mode === 'register' ? t('login.register') : t('login.title')) + ' · Omega AI Proxy';
}

/** Lokale Registrierung: Benutzername, E-Mail-Adresse und zweimal dasselbe Passwort */
function registerForm(info) {
  const min = info.min_password_length || 10;
  const username = h('input', { id: 'reg-user', name: 'username', class: 'field mono', autocomplete: 'username', required: true, autofocus: true, maxlength: 64, pattern: '[A-Za-z0-9][A-Za-z0-9._\\-]*', title: t('register.username_rule') });
  const email = h('input', { id: 'reg-mail', name: 'email', type: 'email', class: 'field', autocomplete: 'email', required: true });
  const pw = h('input', { id: 'reg-pw', name: 'password', type: 'password', class: 'field', autocomplete: 'new-password', required: true, minlength: min });
  const pw2 = h('input', { id: 'reg-pw2', name: 'password2', type: 'password', class: 'field', autocomplete: 'new-password', required: true, minlength: min });
  const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
  const sent = h('div', { class: 'notice ok', role: 'status', hidden: true });
  const submit = h('button', { class: 'btn primary wide', type: 'submit' }, t('login.register'));
  // Beim Tippen prüfen, damit der Browser die Abweichung gleich am Feld meldet
  const match = () => pw2.setCustomValidity(pw2.value && pw.value !== pw2.value ? t('password.mismatch') : '');
  pw.addEventListener('input', match);
  pw2.addEventListener('input', match);
  const form = h('form', {
    onsubmit: async (e) => {
      e.preventDefault();
      match();
      if (pw.value !== pw2.value) { error.textContent = t('password.mismatch'); error.hidden = false; return; }
      submit.disabled = true;
      error.hidden = true;
      const name = username.value.trim().toLowerCase();
      try {
        const res = await api('POST', '/login/register', { username: name, email: email.value.trim(), password: pw.value }, true);
        try { localStorage.setItem(LOGIN_KEY, JSON.stringify({ username: name })); } catch { /* nur Komfort */ }
        if (res && res.confirm) {
          form.replaceChildren(sent);
          sent.textContent = t('register.mail_sent', { email: email.value.trim() });
          sent.hidden = false;
          return;
        }
        state.me = await api('GET', '/me');
        afterLogin();
      } catch (err) {
        error.textContent = err.message;
        error.hidden = false;
      } finally {
        submit.disabled = false;
      }
    },
  },
  info.setup ? h('div', { class: 'notice', role: 'status' }, t('register.first_admin')) : null,
  h('div', { class: 'field-group' }, h('label', { for: 'reg-user' }, t('login.username')), username),
  h('div', { class: 'field-group' }, h('label', { for: 'reg-mail' }, t('register.email')), email),
  h('div', { class: 'field-group' }, h('label', { for: 'reg-pw' }, t('login.password')), pw),
  h('div', { class: 'field-group' }, h('label', { for: 'reg-pw2' }, t('register.password_again')), pw2),
  error,
  submit,
  h('span', { class: 'hint' }, t('password.min', { n: min }) + (info.verify_email ? ' ' + t('register.verify_hint') : '')),
  h('p', { class: 'hint' }, tx('register.have_account', { link: h('a', { href: '#/login' }, t('login.title')) })));
  return form;
}

/** Horizontales Balkendiagramm: je eine Zeile mit Name, Balken und Wert; die Balken sind auf
 *  den größten Wert skaliert. `rows` sind Objekte mit `name` und `value`, in der gegebenen
 *  Reihenfolge (oben der größte Wert). */
function hbars(rows, label, fmt) {
  const max = Math.max(1, ...rows.map((r) => r.value));
  return h('div', { class: 'chart-h', role: 'img', 'aria-label': label },
    rows.map((r) => h('div', {},
      h('span', { class: 'mono bar-name', title: r.name }, r.name),
      h('div', { class: 'bar-track' }, h('div', { style: { width: (r.value / max * 100) + '%' } })),
      h('span', { class: 'mono' }, fmt(r.value)))));
}

// ---------- Öffentliches Dashboard ----------

/** Balkendiagramm aus Werten; der letzte Balken ist hervorgehoben. */
function bars(values, label, axis, fmt = num) {
  const max = Math.max(1, ...values);
  return [
    h('div', { class: 'chart', role: 'img', 'aria-label': label },
      values.map((v, i) => h('div', { class: i === values.length - 1 ? 'now' : null, style: { height: (v / max * 100) + '%' }, title: fmt(v, i) }))),
    axis ? h('div', { class: 'chart-axis' }, axis.map((a) => h('span', {}, a))) : null,
  ];
}

/** Das öffentliche Dashboard: die aktuelle Auslastung, die Nutzung über 30 Tage oder der
 *  Zeitplan zum Lesen. `switchTo` schaltet zwischen den Ansichten um, zum Beispiel über die
 *  Adresse oder auf der Anmeldeseite ohne Adresswechsel. */
async function publicBoard(view, switchTo) {
  const showSchedule = view === 'kalender';
  const showUsage = view === 'nutzung';
  const [pub, plan, daily] = await Promise.all([
    showSchedule || showUsage ? Promise.resolve(null) : api('GET', '/public/dashboard'),
    showSchedule ? api('GET', '/public/schedule').catch(() => null) : Promise.resolve(null),
    showUsage ? api('GET', '/public/usage?days=30').catch(() => null) : Promise.resolve(null),
  ]);
  // Letzte Probe je Rechner
  const latest = {};
  for (const s of (pub ? pub.samples : [])) latest[s.node] = s;
  const nodes = Object.values(latest);
  const budget = nodes.reduce((a, s) => a + (s.budget_mb || 0), 0);
  const used = nodes.reduce((a, s) => a + s.used_mb, 0);
  const share = budget ? Math.round(used / budget * 100) : 0;
  const hourly = pub ? pub.hourly : [];
  const total = hourly.reduce((a, x) => a + x.requests, 0);
  const peak = hourly.reduce((a, x) => (x.requests > a.requests ? x : a), hourly[0] || { requests: 0, hour: '' });
  const waiting = nodes.reduce((a, s) => a + s.waiting, 0);
  // Kopf mit den drei Ansichts-Knöpfen. Die Knöpfe stehen immer direkt neben dem Titel, der
  // Hinweistext darunter: so springt nichts, wenn die eine Ansicht ihn hat und die andere nicht.
  const header = (title, sub) => h('header', { class: 'page-head stack' },
    h('div', { class: 'head-line' },
      h('div', {}, h('div', { class: 'cap' }, t('public.cap')), h('h1', {}, title)),
      h('div', { class: 'actions' },
        h('button', { class: 'btn' + (view === 'auslastung' ? ' primary' : ''), type: 'button', onclick: () => switchTo('auslastung') }, t('public.load')),
        h('button', { class: 'btn' + (showUsage ? ' primary' : ''), type: 'button', onclick: () => switchTo('nutzung') }, t('public.usage')),
        h('button', { class: 'btn' + (showSchedule ? ' primary' : ''), type: 'button', onclick: () => switchTo('kalender') }, t('public.schedule')))),
    sub ? h('p', { class: 'muted' }, sub) : null);
  if (showSchedule) {
    return h('div', { class: 'stack' },
      header(t('public.schedule'), t('public.schedule_sub')),
      plan ? publicCalendarCard(plan) : h('p', { class: 'empty' }, t('public.schedule_unavailable')));
  }
  if (showUsage) {
    return h('div', { class: 'stack' },
      header(t('public.usage'), t('public.usage_sub')),
      daily ? usageBoard(daily) : h('p', { class: 'empty' }, t('public.usage_unavailable')));
  }
  return h('div', { class: 'stack' },
    header(t('public.load'), null),
    h('div', { class: 'kpis' },
      h('div', { class: 'kpi' }, h('span', {}, t('public.memory_now')), h('span', { class: 'value accent' }, share + ' %'), h('span', { class: 'sub' }, t('common.of', { a: mb(used), b: mb(budget) }))),
      h('div', { class: 'kpi' }, h('span', {}, t('public.requests_24h')), h('span', { class: 'value' }, num(total))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.most_requests')), h('span', { class: 'value' }, peak && peak.requests ? t('common.oclock', { time: peak.hour.slice(11, 16) }) : '–')),
      h('div', { class: 'kpi' }, h('span', {}, t('public.queue')), h('span', { class: 'value' }, num(waiting)))),
    h('figure', { class: 'card' },
      h('figcaption', { class: 'card-head' }, h('b', {}, t('public.last_24h')), h('span', { class: 'muted' }, t('public.requests_per_hour'))),
      bars(hourly.map((x) => x.requests), t('public.requests_per_hour_24h'),
        hourly.length ? [hourly[0].hour.slice(11, 16), hourly[Math.floor(hourly.length / 2)].hour.slice(11, 16), t('common.now')] : [])),
    pub && pub.nodes ? [
      h('div', { class: 'row top' }, pub.nodes.map(publicNodeCard)),
      h('div', { class: 'legend' },
        h('span', {}, h('span', { class: 'dot bad' }), t('public.legend_busy')),
        h('span', {}, h('span', { class: 'dot warn' }), t('public.legend_recent')),
        h('span', {}, h('span', { class: 'dot good' }), t('public.legend_idle'))),
      h('p', { class: 'hint' }, t('public.models_hint'))]
      : h('div', { class: 'row' }, nodes.map((s) => h('div', { class: 'card grow' },
        h('div', { class: 'card-head' }, h('h2', { class: 'mono' }, s.node), h('span', { class: 'mono muted' }, mb(s.used_mb) + ' / ' + mb(s.budget_mb))),
        meter(t('public.memory'), s.used_mb, s.budget_mb, mb),
        h('span', { class: 'muted' }, [tn('public.node_loaded', s.loaded), tn('public.node_running', s.in_flight), tn('public.node_waiting', s.waiting)].join(' · '))))));
}

/** Ein Rechner im öffentlichen Dashboard: die geladenen Modelle mit Namen wie auf der
 *  Statusseite und je Modell eine Ampel, ob es gerade jemand nutzt. Uncensored Modelle kommen
 *  ohne Namen. */
function publicNodeCard(n) {
  const sum = (field) => n.models.reduce((a, m) => a + m[field], 0);
  const budget = n.budget_mb || 0;
  const name = (m) => m.model == null ? t('public.hidden_model') : m.model;
  const minutes = (secs) => Math.max(1, Math.round(secs / 60));
  const usage = (m) => {
    switch (m.usage) {
      case 'busy': return h('span', { class: 'chip bad' }, t('public.busy'));
      case 'loading': return h('span', { class: 'chip bad' }, t('status.loading'));
      case 'unloading': return h('span', { class: 'chip' }, t('status.unloading'));
      case 'recent': return h('span', { class: 'chip warn' }, m.idle_secs < 60 ? t('public.recent_now') : t('public.recent', { min: minutes(m.idle_secs) }));
      default: return h('span', { class: 'chip good' }, t('public.idle', { min: minutes(m.idle_secs) }));
    }
  };
  return h('section', { class: 'card grow' },
    h('div', { class: 'card-head' },
      h('div', { class: 'actions' }, h('h2', { class: 'mono' }, n.name),
        n.in_pool ? null : h('span', { class: 'chip bad' }, t('pool.not_in_pool'))),
      h('span', { class: 'mono muted' }, mb(n.used_mb) + ' / ' + mb(n.budget_mb))),
    h('div', { class: 'membar', role: 'img', 'aria-label': t('status.membar', { name: n.name }) + ' ' + n.models.map((m) => name(m) + ' ' + mb(m.mb)).join(', ') },
      n.models.map((m) => h('div', { class: (m.model == null ? 'hidden' : m.engine) + (m.usage === 'loading' || m.usage === 'unloading' ? ' loading' : ''), style: { width: (budget ? m.mb / budget * 100 : 0) + '%' }, title: name(m) + ' · ' + mb(m.mb) }, name(m)))),
    n.models.length ? h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('col.model')), h('th', { class: 'num' }, t('public.memory')), h('th', {}, t('col.status')))),
      h('tbody', {}, n.models.map((m) => h('tr', {},
        h('td', {}, h('div', { class: 'mono' + (m.model == null ? ' muted' : '') }, name(m)), h('span', { class: 'hint' }, ENGINE[m.engine] || m.engine)),
        h('td', { class: 'num' }, mb(m.mb)),
        h('td', {}, usage(m)))))))
      : h('p', { class: 'empty' }, t('status.none_loaded')),
    h('span', { class: 'muted' }, [tn('public.node_running', sum('in_flight')), tn('public.node_waiting', sum('waiting'))].join(' · ')));
}

/** Der Zeitplan zum Lesen: derselbe Kalender wie in der Verwaltung, aber ohne Anlegen, ohne
 *  Ersteller und bei der exklusiven Nutzung ohne Namen. `open` zeigt das Einzelblatt. */
function publicCalendarCard(entries) {
  const weekStart = startOfWeek(state.publicWeek || 0);
  const weekEnd = new Date(weekStart.getTime() + 7 * 86400000);
  const label = t('cal.week', { n: isoWeek(weekStart) }) + ' · ' + weekStart.toLocaleDateString(loc(), { day: '2-digit', month: '2-digit' }) + '–'
    + new Date(weekEnd.getTime() - 1).toLocaleDateString(loc(), { day: '2-digit', month: '2-digit', year: 'numeric' });
  const shiftWeek = (d) => { state.publicWeek = d === 0 ? 0 : (state.publicWeek || 0) + d; render(); };
  const showEntry = (e) => openOverlay(KIND_LABEL[e.kind.kind] + ': ' + e.subject, (close) => h('div', { class: 'stack small' },
    h('dl', { class: 'facts' },
      h('dt', {}, t('cal.when')), h('dd', {}, e.describe),
      h('dt', {}, t('cal.state')), h('dd', {}, e.active ? t('cal.active') : t('cal.inactive')),
      e.note ? [h('dt', {}, t('cal.note')), h('dd', {}, e.note)] : null),
    h('div', { class: 'actions' }, h('button', { class: 'btn', type: 'button', onclick: close }, t('common.close')))));
  return h('section', { class: 'card' },
    h('div', { class: 'card-head' },
      h('h2', { class: 'mono' }, label),
      h('div', { class: 'actions' },
        h('button', { class: 'btn icon', type: 'button', 'aria-label': t('cal.prev_week'), onclick: () => shiftWeek(-1) }, '‹'),
        h('button', { class: 'btn', type: 'button', onclick: () => shiftWeek(0) }, t('cal.today')),
        h('button', { class: 'btn icon', type: 'button', 'aria-label': t('cal.next_week'), onclick: () => shiftWeek(1) }, '›'))),
    calendarToolbar(permanentEntries(entries), showEntry),
    h('div', { class: 'cal-card' }, weekCalendar(entries, weekStart, { open: showEntry })));
}

/** Auf der Seite selbst: die Ansicht steckt in der Adresse und ist damit verlinkbar. */
async function publicPage(arg) {
  const view = arg === 'kalender' ? 'kalender' : arg === 'nutzung' ? 'nutzung' : 'auslastung';
  const hash = (v) => v === 'kalender' ? 'public/kalender' : v === 'nutzung' ? 'public/nutzung' : 'public';
  return publicBoard(view, (v) => go(hash(v)));
}

// ---------- Bausteine für Verbrauch ----------

function meter(label, used, limit, fmt = num) {
  const share = limit ? Math.min(100, used / limit * 100) : 0;
  return h('div', { class: 'meter' },
    h('div', { class: 'meter-head' }, h('span', {}, label), h('span', { class: 'mono' }, fmt(used) + (limit ? ' / ' + fmt(limit) : ''))),
    h('div', { class: 'track' }, h('div', { class: share >= 90 ? 'full' : null, style: { width: share + '%' } })));
}

/** Fortschritt eines Kontingents für alle begrenzten Zeiträume */
function quotaMeters(q, usage) {
  const rows = [];
  for (const p of Object.keys(PERIOD)) {
    if (q.tokens[p] != null) rows.push(meter(t('quota.meter_tokens', { period: PERIOD[p] }), tok(usage[p]), q.tokens[p], tokens));
    if (q.requests[p] != null) rows.push(meter(t('quota.meter_requests', { period: PERIOD[p] }), usage[p].requests, q.requests[p]));
  }
  if (!rows.length) rows.push(h('span', { class: 'muted' }, t('quota.unlimited_total', { tokens: tokens(tok(usage.total)) })));
  return rows;
}

function personLabel(p) {
  if (p.group_total) return t('quota.group_total');
  if (p.user) return p.user;
  return p.usage ? t('quota.no_owner') : t('quota.no_usage_yet');
}

function keyState(k) {
  if (k.revoked) return h('span', { class: 'muted' }, t('key.revoked'));
  if (k.recording) return h('span', { class: 'status' }, h('span', { class: 'dot accent' }), k.recording);
  return h('span', { class: 'status' }, h('span', { class: 'dot good' }), t('key.active'));
}

function quotaLabel(k) {
  if (k.is_super) return h('span', { class: 'chip accent' }, t('key.super'));
  if (!k.quota) return h('span', { class: 'muted' }, t('key.unlimited'));
  return k.quota.name;
}

// ---------- Übersicht ----------

async function overview() {
  const me = state.me = await api('GET', '/me');
  const active = me.keys.filter((k) => !k.revoked);
  const sum = (f) => active.reduce((a, k) => a + f(k.usage), 0);
  const parts = [
    head(t('section.personal'), t('page.overview'), t('overview.sub')),
    h('div', { class: 'kpis' },
      h('div', { class: 'kpi' }, h('span', {}, t('usage.tokens_today')), h('span', { class: 'value' }, tokens(sum((u) => tok(u.day))))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.requests_today')), h('span', { class: 'value' }, num(sum((u) => u.day.requests)))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.tokens_month')), h('span', { class: 'value' }, tokens(sum((u) => tok(u.month))))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.requests_month')), h('span', { class: 'value' }, num(sum((u) => u.month.requests)))),
      h('div', { class: 'kpi' }, h('span', {}, t('overview.active_keys')), h('span', { class: 'value' }, num(active.length)))),
  ];
  const quotaCard = h('section', { class: 'card grow' }, h('h2', {}, t('overview.quotas')),
    me.quotas.length ? me.quotas.map((q) => h('div', { class: 'meter' },
      h('b', {}, q.name, uncTag(q.uncensored)), h('span', { class: 'hint' }, q.describe + (q.owner ? ' · ' + t('overview.quota_by', { name: q.owner }) : '')),
      q.shared ? h('span', { class: 'hint' }, t('overview.shared_quota')) : null,
      quotaMeters(q, q.usage[0].usage)))
      : h('p', { class: 'empty' }, atLeast('lecturer') ? t('overview.no_quota_lecturer', { role: ROLE[role()] })
        : t('overview.no_quota')));
  parts.push(h('div', { class: 'row top' }, keysTableCard(me.keys, true), quotaCard));
  // Nur die eigenen Kontingente; die anderer stehen für Administratoren auf einer eigenen Seite.
  const ownQuotas = me.managed ? me.managed.quotas.filter((q) => q.owner_id === me.user.id) : [];
  if (me.managed) {
    parts.push(h('section', { class: 'card' },
      h('div', { class: 'card-head' }, h('h2', {}, t('overview.my_quotas')), h('a', { href: '#/groups' }, t('page.groups'))),
      ownQuotas.length ? pagedTable('overview.quotas', ownQuotas.flatMap((q) => (q.usage.length ? q.usage : [{ user: null, usage: null }]).map((p) => [q, p])),
        h('tr', {}, h('th', {}, t('col.quota')), h('th', {}, t('col.assigned')), h('th', {}, t('col.person')), h('th', { class: 'num' }, t('usage.tokens_today')), h('th', { class: 'num' }, t('usage.requests_today')), h('th', { class: 'num' }, t('usage.tokens_total'))),
        ([q, p]) => h('tr', {},
          h('td', {}, h('a', { href: '#/quota/' + q.id }, q.name), uncTag(q.uncensored)), h('td', {}, q.target || '–'), h('td', { class: 'mono' }, personLabel(p)),
          h('td', { class: 'num' }, p.usage ? tokens(tok(p.usage.day)) : '–'), h('td', { class: 'num' }, p.usage ? num(p.usage.day.requests) : '–'),
          h('td', { class: 'num' }, p.usage ? tokens(tok(p.usage.total)) : '–')))
        : h('p', { class: 'empty' }, t('overview.no_quotas'))));
  }
  if (me.system) {
    const s = me.system;
    parts.push(h('section', { class: 'card' },
      h('div', { class: 'card-head' }, h('h2', {}, t('overview.system')), h('span', { class: 'muted' }, tn('overview.users', s.users) + ' · ' + tn('overview.active_keys_n', s.keys))),
      h('div', { class: 'kpis' },
        h('div', { class: 'kpi' }, h('span', {}, t('usage.requests_today')), h('span', { class: 'value' }, num(s.usage.day.requests))),
        h('div', { class: 'kpi' }, h('span', {}, t('usage.tokens_today')), h('span', { class: 'value' }, tokens(tok(s.usage.day)))),
        h('div', { class: 'kpi' }, h('span', {}, t('usage.tokens_total')), h('span', { class: 'value' }, tokens(tok(s.usage.total))))),
      bars(s.hourly.map((x) => x.requests), t('public.requests_per_hour_24h'),
        s.hourly.length ? [s.hourly[0].hour.slice(11, 16), s.hourly[12].hour.slice(11, 16), t('common.now')] : [])));
  }
  return h('div', { class: 'stack' }, parts);
}

function keysTableCard(keys, compact) {
  return h('section', { class: 'card grow' },
    h('div', { class: 'card-head' }, h('h2', {}, t('keys.title')), compact ? h('a', { href: '#/keys' }, t('keys.manage_all')) : null),
    keys.length ? pagedTable('overview.keys', keys,
      h('tr', {}, h('th', {}, t('col.key')), h('th', {}, t('col.quota')), h('th', { class: 'num' }, t('usage.tokens_today')), h('th', { class: 'num' }, t('usage.requests_today')), h('th', { class: 'num' }, t('usage.tokens_total')), h('th', {}, t('col.status'))),
      (k) => h('tr', { class: k.revoked ? 'dim' : null },
        h('td', { class: 'mono' }, k.name, uncTag(k.uncensored)), h('td', {}, quotaLabel(k)),
        h('td', { class: 'num' }, tokens(tok(k.usage.day))), h('td', { class: 'num' }, num(k.usage.day.requests)),
        h('td', { class: 'num' }, tokens(tok(k.usage.total))), h('td', {}, keyState(k))))
      : h('p', { class: 'empty' }, t('keys.none')));
}

// ---------- Nutzung ----------

/** Der Zeitraum der Seite Nutzung: die letzten 30 Tage oder ein abgelaufener Monat ("2026-10") */
function usageSpan(month) {
  if (!month) return { month: null, label: t('usage.last30'), kpi: t('usage.kpi_30'), phrase: t('usage.phrase_30') };
  const name = monthName(month);
  return { month, label: name, kpi: t('usage.kpi_month'), phrase: t('usage.phrase_month', { month: name }) };
}

/** "2026-10" als „Oktober 2026“ */
function monthName(month) {
  const [y, m] = month.split('-').map(Number);
  return new Date(y, m - 1, 1).toLocaleDateString(loc(), { month: 'long', year: 'numeric' });
}

/** Kennzahlen und beide Balkendiagramme über den Zeitraum `span`, je ein Balken je Tag. Die
 *  Admin-Seite Nutzung und die öffentliche Ansicht desselben Namens teilen sich diesen Aufbau;
 *  es sind nur aggregierte Systemwerte, ohne Personen. Ein Monat hat so viele Balken wie Tage,
 *  der Schnitt je Tag teilt durch ihre Zahl. */
function usageBoard(days, span = usageSpan()) {
  const short = shortDate;
  const full = (d) => {
    const [y, m, dd] = d.split('-').map(Number);
    return new Date(y, m - 1, dd).toLocaleDateString(loc(), { weekday: 'short', day: '2-digit', month: '2-digit', year: 'numeric' });
  };
  const axis = days.length
    ? [short(days[0].day), short(days[Math.floor(days.length / 2)].day), span.month ? short(days[days.length - 1].day) : t('common.today')]
    : [];
  const sum = (f) => days.reduce((a, x) => a + f(x), 0);
  const total = sum((x) => x.requests);
  const peak = days.reduce((a, x) => (a && a.requests >= x.requests ? a : x), null);
  const chart = (title, values, fmt) => h('figure', { class: 'card' },
    h('figcaption', { class: 'card-head' }, h('b', {}, title), h('span', { class: 'muted' }, span.label + ' · ' + t('usage.bar_per_day'))),
    h('div', { class: 'chart-body' }, bars(values, title + ' · ' + span.label, axis, (v, i) => full(days[i].day) + ' · ' + fmt(v))));
  return [
    h('div', { class: 'kpis' },
      h('div', { class: 'kpi' }, h('span', {}, t('usage.kpi_requests', { span: span.kpi })), h('span', { class: 'value' }, num(total))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.kpi_input', { span: span.kpi })), h('span', { class: 'value' }, tokens(sum((x) => x.tokens - x.completion_tokens)))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.kpi_output', { span: span.kpi })), h('span', { class: 'value' }, tokens(sum((x) => x.completion_tokens)))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.requests_per_day')), h('span', { class: 'value' }, num(days.length ? Math.round(total / days.length) : 0))),
      h('div', { class: 'kpi' }, h('span', {}, t('usage.most_requests')), h('span', { class: 'value' }, peak && peak.requests ? short(peak.day) : '–'))),
    h('div', { class: 'charts' },
      chart(t('usage.requests_per_day'), days.map((x) => x.requests), num),
      chart(t('usage.tokens_per_day'), days.map((x) => x.tokens), tokens)),
  ];
}

/** Die Seite Nutzung: Anfragen und Token aller Nutzer über die letzten 30 Tage oder einen
 *  abgelaufenen Monat, je ein Balken je Tag, die Wartezeiten in der Warteschlange, darunter die
 *  Top-10-Personen nach Anfragen und nach Token und die Anteile der Modelle an Ladezeit, Anfragen
 *  und Token. Monate kommen aus ihrer Übersicht; die Top-Liste gibt es nur, solange die
 *  Anfrage-Metadaten des Monats noch da sind. Dieselben Tages-Diagramme gibt es als Ansicht des
 *  öffentlichen Dashboards; die Top-Liste nennt Namen und bleibt deshalb Administratoren
 *  vorbehalten. `arg` ist "detail", ein Monat wie "2026-10" oder beides ("detail/2026-10"). */
async function usagePage(arg) {
  const parts = (arg || '').split('/');
  const detailed = parts[0] === 'detail';
  const month = parts.find((p) => /^\d{4}-\d{2}$/.test(p)) || null;
  const span = usageSpan(month);
  const path = (detail, m) => ['usage', detail ? 'detail' : null, m].filter(Boolean).join('/');
  const [months, data] = await Promise.all([
    api('GET', '/usage/months'),
    month ? api('GET', '/usage/months/' + month) : null,
  ]);
  const years = [...new Set(months.map((m) => m.slice(0, 4)))];
  const picker = h('select', { class: 'field span-picker', 'aria-label': t('usage.span'), onchange: (e) => go(path(detailed, e.target.value)) },
    h('option', { value: '', selected: !month }, t('usage.current')),
    years.map((y) => h('optgroup', { label: y },
      months.filter((m) => m.startsWith(y)).map((m) => h('option', { value: m, selected: m === month }, monthName(m))))));
  const toggle = [
    picker,
    h('button', { class: 'btn' + (detailed ? '' : ' primary'), type: 'button', onclick: () => go(path(false, month)) }, t('usage.simple')),
    h('button', { class: 'btn' + (detailed ? ' primary' : ''), type: 'button', onclick: () => go(path(true, month)) }, t('usage.detailed')),
  ];
  if (detailed) {
    return h('div', { class: 'stack' },
      head(t('section.admin'), t('page.usage'), t('usage.sub_detail', { span: span.phrase }), ...toggle),
      usageDetail(data ? data.hourly : await api('GET', '/usage/hourly?days=30'), span));
  }
  const [days, top, wait, models] = data
    ? [data.days, data.top, data.wait, data.models]
    : await Promise.all([
      api('GET', '/usage/daily?days=30'),
      api('GET', '/usage/top?days=30&limit=10'),
      api('GET', '/usage/wait?days=30'),
      api('GET', '/usage/models?days=30'),
    ]);
  // Gesamt über alle gemessenen Anfragen, je Ursache nur über die Anfragen, die darauf warteten
  const waitRow = (label, w) => h('tr', {},
    h('td', {}, label), h('td', { class: 'num' }, num(w.requests)),
    [w.min_ms, w.max_ms, w.avg_ms, w.median_ms].map((ms) => h('td', { class: 'num' }, millis(ms))));
  const topCard = (title, rows, value, fmt) => h('section', { class: 'card grow' },
    h('div', { class: 'card-head' }, h('h2', {}, title), h('span', { class: 'muted' }, span.label + ' · ' + t('usage.top10'))),
    rows.length ? hbars(rows.map((r) => ({ name: r.username, value: value(r) })), title + ' · ' + span.label, fmt)
      : h('p', { class: 'empty' }, t('usage.none')));
  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.usage'), t('usage.sub', { span: span.phrase }), ...toggle),
    usageBoard(days, span),
    h('section', { class: 'card' },
      h('div', { class: 'card-head' }, h('h2', {}, t('usage.wait')),
        h('span', { class: 'muted' }, span.label + ' · ' + t('usage.wait_sub'))),
      h('div', { class: 'table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, ['cause', 'requests', 'min', 'max', 'avg', 'median']
          .map((k, i) => h('th', i ? { class: 'num' } : {}, t('usage.wait_col.' + k))))),
        h('tbody', {},
          waitRow(t('usage.wait_total'), wait.total),
          waitRow(t('usage.wait_loading'), wait.loading),
          waitRow(t('usage.wait_queued'), wait.queued))))),
    // Ohne Anfrage-Metadaten des Monats keine Top-Liste
    top ? h('div', { class: 'row top' },
      topCard(t('usage.most_requests'), top.by_requests, (r) => r.requests, num),
      topCard(t('usage.most_tokens'), top.by_tokens, (r) => r.tokens, tokens)) : null,
    modelPies(models, span));
}

/** Eine Dauer in Sekunden, in min oder h */
function duration(secs) {
  if (secs < 3600) return Math.round(secs / 60) + ' min';
  return (secs / 3600).toLocaleString(loc(), { maximumFractionDigits: 1 }) + ' h';
}

/** Höchstens so viele Modelle bekommen eine eigene Farbe, die übrigen fallen unter „Andere“ */
const PIE_SLOTS = 5;

/** Die drei Tortendiagramme der Seite Nutzung: Ladezeit, beantwortete Anfragen und generierte
 *  Token je Modell. Die Modelle mit dem größten Anteil über alle drei bekommen feste Farben, damit
 *  ein Modell in jedem Diagramm gleich aussieht; die übrigen sind „Andere“. */
function modelPies(m, span) {
  const id = (s) => s.engine + '/' + s.model;
  const lists = [m.loaded_secs, m.requests, m.tokens];
  const weight = {};
  for (const list of lists) {
    const total = list.reduce((a, s) => a + s.value, 0);
    for (const s of list) weight[id(s)] = (weight[id(s)] || 0) + s.value / total;
  }
  const slot = {};
  Object.keys(weight).sort((a, b) => weight[b] - weight[a] || a.localeCompare(b))
    .slice(0, PIE_SLOTS).forEach((k, i) => { slot[k] = i + 1; });
  const card = (title, list, fmt, empty) => {
    const total = list.reduce((a, s) => a + s.value, 0);
    // Feste Reihenfolge der Farben, „Andere“ zuletzt
    const named = list.filter((s) => slot[id(s)]).sort((a, b) => slot[id(a)] - slot[id(b)]);
    const rest = list.filter((s) => !slot[id(s)]);
    const parts = named.map((s) => ({ name: s.model, engine: s.engine, value: s.value, color: 'var(--series-' + slot[id(s)] + ')' }));
    if (rest.length) {
      parts.push({ name: t('usage.others', { n: rest.length }), value: rest.reduce((a, s) => a + s.value, 0), color: 'var(--series-other)' });
    }
    const pct = (v) => (v / total < 0.001 ? '< ' + (0.1).toLocaleString(loc()) : (v / total * 100).toLocaleString(loc(), { maximumFractionDigits: v / total < 0.1 ? 1 : 0 })) + ' %';
    return h('figure', { class: 'card' },
      h('figcaption', { class: 'card-head' }, h('b', {}, title), h('span', { class: 'muted' }, span.label)),
      total ? h('div', { class: 'chart-body pie-body' },
        donut(parts, total, title + ' · ' + span.label, (p) => p.name + ' · ' + pct(p.value) + ' · ' + fmt(p.value), fmt(total)),
        h('table', { class: 'pie-legend' }, h('tbody', {}, parts.map((p) => h('tr', {},
          h('td', {}, h('span', { class: 'swatch', style: { background: p.color } })),
          h('td', { class: 'mono pie-name', title: p.engine ? p.name + ' (' + ENGINE[p.engine] + ')' : p.name }, p.name, uncTag(p.engine && uncensoredModel(p.engine + '/' + p.name))),
          h('td', { class: 'num' }, pct(p.value)),
          h('td', { class: 'num muted' }, fmt(p.value)))))))
        : h('p', { class: 'empty' }, empty));
  };
  return h('div', { class: 'charts pies' },
    card(t('usage.pie_load'), m.loaded_secs, duration, t('usage.pie_load_none')),
    card(t('usage.pie_requests'), m.requests, num, t('usage.pie_requests_none')),
    card(t('usage.pie_tokens'), m.tokens, tokens, t('usage.pie_tokens_none')));
}

/** Ring aus `parts` ({ value, color }), im Uhrzeigersinn ab zwölf Uhr; `tip` liefert den
 *  Tooltip eines Segments, `center` steht in der Mitte. */
function donut(parts, total, label, tip, center) {
  const svg = document.createElementNS(SVG, 'svg');
  for (const [k, v] of Object.entries({ viewBox: '0 0 120 120', class: 'donut', role: 'img', 'aria-label': label })) svg.setAttribute(k, v);
  const el = (name, attrs, text) => {
    const e = document.createElementNS(SVG, name);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
    if (text != null) e.textContent = text;
    return e;
  };
  const R = 56, r = 36, c = 60;
  const at = (rad, a) => [c + rad * Math.sin(a), c - rad * Math.cos(a)];
  let start = 0;
  for (const p of parts) {
    const sweep = p.value / total * 2 * Math.PI;
    // Ein volles Segment lässt sich nicht als ein Bogen zeichnen
    const shape = sweep >= 2 * Math.PI - 1e-6
      ? el('path', { d: `M${c} ${c - R}A${R} ${R} 0 1 1 ${c} ${c + R}A${R} ${R} 0 1 1 ${c} ${c - R}ZM${c} ${c - r}A${r} ${r} 0 1 0 ${c} ${c + r}A${r} ${r} 0 1 0 ${c} ${c - r}Z`, 'fill-rule': 'evenodd' })
      : (() => {
        const end = start + sweep, large = sweep > Math.PI ? 1 : 0;
        const [x0, y0] = at(R, start), [x1, y1] = at(R, end), [x2, y2] = at(r, end), [x3, y3] = at(r, start);
        return el('path', { d: `M${x0} ${y0}A${R} ${R} 0 ${large} 1 ${x1} ${y1}L${x2} ${y2}A${r} ${r} 0 ${large} 0 ${x3} ${y3}Z` });
      })();
    // Über CSSOM, nicht als style-Attribut: das verbietet die CSP (style-src 'self')
    shape.style.fill = p.color;
    shape.append(el('title', {}, tip(p)));
    svg.append(shape);
    start += sweep;
  }
  svg.append(el('text', { x: c, y: c, class: 'donut-total', 'text-anchor': 'middle', 'dominant-baseline': 'central' }, center));
  return svg;
}

/** Heatmap: Spalten sind die Tage, Zeilen die 24 Stunden. Hohe Werte leuchten in Orange, niedrige
 *  verschwinden fast im Grund (--heat-low und --heat-high); Stunden ohne Wert (`null`) bleiben
 *  leer. Der Wert steht im Tooltip. `toToday`: die Tage enden heute; sonst ist es ein Monat. */
function heatmap(days, value, fmt, label, toToday = true) {
  const values = days.flatMap((d) => d.hours.map(value)).filter((v) => v != null);
  const max = Math.max(0, ...values);
  const css = getComputedStyle(document.documentElement);
  const rgb = (name) => css.getPropertyValue(name).trim().split(/\s+/).map(Number);
  const dark = rgb('--heat-low'), bright = rgb('--heat-high');
  const color = (v) => {
    const f = max ? v / max : 0;
    return 'rgb(' + dark.map((c, i) => Math.round(c + (bright[i] - c) * f)).join(',') + ')';
  };
  const date = (d) => {
    const [y, m, dd] = d.split('-').map(Number);
    return new Date(y, m - 1, dd).toLocaleDateString(loc(), { weekday: 'short', day: '2-digit', month: '2-digit', year: 'numeric' });
  };
  const pad = (n) => String(n).padStart(2, '0');
  const grid = h('div', { class: 'heatmap', role: 'img', 'aria-label': label, style: { gridTemplateColumns: 'auto repeat(' + days.length + ', 1fr)' } });
  for (let hr = 0; hr < 24; hr++) {
    grid.append(h('span', { class: 'heat-hour' }, hr % 3 === 0 ? pad(hr) : ''));
    for (const d of days) {
      const v = value(d.hours[hr]);
      const tip = date(d.day) + ' · ' + t('common.hours_range', { from: pad(hr), to: pad(hr + 1) }) + ' · ' + (v == null ? t('usage.no_requests') : fmt(v));
      grid.append(h('div', { class: 'heat-cell' + (v == null ? ' none' : ''), style: v == null ? null : { background: color(v) }, title: tip }));
    }
  }
  // Tage als Achse: jeder siebte, bis heute vom letzten aus gezählt, im Monat ab dem Ersten
  grid.append(h('span', {}));
  days.forEach((d, i) => {
    const back = days.length - 1 - i;
    const label = toToday ? (back === 0 ? t('common.today') : back % 7 === 0) : i % 7 === 0;
    grid.append(h('span', { class: 'heat-day' }, label === true ? shortDate(d.day) : label || ''));
  });
  return [
    grid,
    h('div', { class: 'heat-legend' },
      h('span', {}, fmt(0)),
      h('div', { class: 'heat-scale', style: { background: 'linear-gradient(to right, ' + color(0) + ', ' + color(max) + ')' } }),
      h('span', {}, fmt(max))),
  ];
}

/** Die Detailansicht der Seite Nutzung: je eine Heatmap für Anfragen, Token und Wartezeit;
 *  bei der Wartezeit lässt sich die Kennzahl umschalten. */
function usageDetail(days, span) {
  const card = (title, sub, ...body) => h('figure', { class: 'card' },
    h('figcaption', { class: 'card-head' }, h('b', {}, title), h('span', { class: 'muted' }, sub)), body);
  const METRICS = [['min_ms', t('usage.metric_min')], ['median_ms', t('usage.metric_median')], ['avg_ms', t('usage.metric_avg')], ['max_ms', t('usage.metric_max')]];
  let metric = state.usageWaitMetric || 'median_ms';
  const waitMap = h('div', { class: 'chart-body' });
  const drawWait = () => {
    const name = METRICS.find(([k]) => k === metric)[1];
    waitMap.replaceChildren(...heatmap(days, (c) => (c.wait ? c.wait[metric] : null), millis, t('usage.wait_per_hour', { metric: name }) + ' · ' + span.label, !span.month));
  };
  drawWait();
  return h('div', { class: 'charts' },
    card(t('usage.requests'), span.label + ' · ' + t('usage.per_hour'),
      h('div', { class: 'chart-body' }, heatmap(days, (c) => c.requests, num, t('public.requests_per_hour') + ' · ' + span.label, !span.month))),
    card(t('usage.tokens'), span.label + ' · ' + t('usage.per_hour'),
      h('div', { class: 'chart-body' }, heatmap(days, (c) => c.tokens, tokens, t('usage.tokens_per_hour') + ' · ' + span.label, !span.month))),
    card(t('usage.wait'), span.label + ' · ' + t('usage.per_hour') + ' · ' + t('usage.wait_combined'),
      segmented('usage-wait', METRICS, metric, (v) => { metric = state.usageWaitMetric = v; drawWait(); }),
      waitMap));
}

// ---------- API-Keys ----------

async function keysPage() {
  const [keys, quotas, recordings, models] = await Promise.all([api('GET', '/keys'), api('GET', '/quotas'), api('GET', '/recordings'), api('GET', '/models')]);
  const me = state.me.user;
  const own = keys.filter((k) => k.user_id === me.id);
  // Nutzbar sind Kontingente, die einem zugeteilt sind oder die man selbst angelegt hat;
  // Administratoren sehen zwar alle, rechnen eigene Keys aber nicht über fremde ab.
  const usable = quotas.filter((q) => q.usable);
  const created = state.createdKey;
  state.createdKey = null;
  const unc = uncensoredInfo();

  const form = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const d = formData(form);
      const body = { name: d.name };
      // Uncensored: erst Hinweis, Zweck und Bestätigung im Dialog
      if (d.kind === 'uncensored-none') return uncensoredKeyDialog(d.name, null);
      const quota = usable.find((q) => String(q.id) === d.kind);
      if (quota && quota.uncensored) return uncensoredKeyDialog(d.name, quota);
      if (d.kind === 'super') body.is_super = true;
      else if (d.kind !== 'none') body.quota_id = Number(d.kind);
      act(async () => { state.createdKey = { ...(await api('POST', '/keys', body)), name: d.name }; });
    },
  },
  h('div', { class: 'fields' },
    h('div', { class: 'field-group' }, h('label', { for: 'key-name' }, t('col.name')),
      h('input', { id: 'key-name', name: 'name', class: 'field mono', required: true, placeholder: t('keys.name_placeholder') })),
    h('div', { class: 'field-group' }, h('label', { for: 'key-kind' }, t('keys.billed_to')),
      h('select', { id: 'key-kind', name: 'kind', class: 'field' },
        usable.map((q) => h('option', { value: q.id }, [q.name, q.target, q.owner && q.owner !== me.username ? t('overview.quota_by', { name: q.owner }) : null, q.uncensored ? t('unc.tag') : null].filter(Boolean).join(' · '))),
        atLeast('lecturer') ? h('option', { value: 'none' }, t('keys.kind_none')) : null,
        unc.may_grant ? h('option', { value: 'uncensored-none' }, t('keys.kind_unc_none')) : null,
        atLeast('admin') ? h('option', { value: 'super' }, t('keys.kind_super')) : null))),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit', disabled: !usable.length && !atLeast('lecturer') }, t('keys.create'))));

  const parts = [head(t('section.personal'), t('page.keys'), t('keys.sub'))];
  if (created) {
    parts.push(h('section', { class: 'card' },
      h('div', { class: 'notice warn' }, t('keys.shown_once')),
      h('div', { class: 'secret' }, h('code', {}, created.key),
        h('button', { class: 'btn small', type: 'button', onclick: (e) => copy(created.key, e.currentTarget) }, t('common.copy'))),
      h('span', { class: 'hint' }, t('keys.created', { name: created.name }))));
  }
  parts.push(h('section', { class: 'card' }, h('h2', {}, t('keys.new')),
    !usable.length && !atLeast('lecturer') ? h('p', { class: 'empty' }, t('keys.no_quota')) : form));
  parts.push(keysManageCard(t('keys.mine'), own, true));
  parts.push(recordingsCard(recordings, own));
  parts.push(endpointsCard(models));
  return h('div', { class: 'stack' }, parts);
}

/** Uncensored Key anlegen: Hinweis, bei eigenem Zugang der Zweck, außer bei Administratoren die
 *  Bestätigung mit Passkey oder Authenticator-App. `quota` ist das Kontingent oder null. */
async function uncensoredKeyDialog(name, quota) {
  const me = state.me.user;
  const own = !quota || quota.owner_id === me.id;
  const confirmNeeded = !atLeast('admin');
  let methods = { totp: false, passkeys: [] };
  if (confirmNeeded) {
    try { methods = await api('GET', '/me/auth'); } catch (e) { state.flash = { kind: 'error', text: e.message }; return render(); }
  }
  const hasPasskey = methods.passkeys.length > 0 && passkeysSupported();
  openOverlay(t('unc.key_title', { name }), (close) => {
    const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
    const fail = (text) => { error.textContent = text; error.hidden = false; };
    const purpose = own ? h('textarea', { id: 'unc-purpose', name: 'purpose', class: 'field', required: true, minlength: 10, rows: 3,
      placeholder: t('unc.purpose_placeholder') }) : null;
    const agree = h('input', { type: 'checkbox', id: 'unc-agree', required: true });
    const code = methods.totp ? h('input', { id: 'unc-code', class: 'field mono', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: 7, placeholder: '123456' }) : null;
    async function submit(confirm) {
      if (!agree.checked) return fail(t('unc.agree_missing'));
      const body = { name, uncensored: true };
      if (quota) body.quota_id = quota.id;
      if (purpose) body.purpose = purpose.value.trim();
      if (confirm) body.confirm = confirm;
      try {
        state.createdKey = { ...(await api('POST', '/keys', body)), name };
        close();
        state.flash = { kind: 'ok', text: t('unc.key_created', { name }) + (confirmNeeded ? ' ' + t('unc.mail_follows') : '') };
        render();
      } catch (err) { fail(err.message); }
    }
    async function withPasskey() {
      try {
        const start = await api('POST', '/me/confirm/passkey');
        await submit({ id: start.id, credential: await usePasskey(start.options) });
      } catch (err) { fail(passkeyError(err)); }
    }
    const form = h('form', {
      class: 'stack small',
      onsubmit: (e) => {
        e.preventDefault();
        if (!confirmNeeded) return submit(null);
        if (code && code.value.trim()) return submit({ code: code.value.trim() });
        return fail(t('confirm.code_missing'));
      },
    },
    h('div', { class: 'notice uncensored' }, h('b', {}, t('unc.attention') + ' '), uncensoredInfo().notice,
      ' ' + t('unc.key_notice')),
    quota ? h('p', {}, t('col.quota') + ': ', h('b', {}, quota.name), quota.purpose ? ' · ' + t('unc.purpose_inline', { purpose: quota.purpose }) : null) : null,
    purpose ? h('div', { class: 'field-group' }, h('label', { for: 'unc-purpose' }, t('unc.purpose_label')), purpose) : null,
    h('label', { class: 'check', for: 'unc-agree' }, agree, t('unc.agree')),
    confirmNeeded && !methods.totp && !methods.passkeys.length
      ? h('div', { class: 'notice warn' }, tx('confirm.setup_first', { link: h('a', { href: '#/account', onclick: close }, t('page.account')) }))
      : null,
    code ? h('div', { class: 'field-group' }, h('label', { for: 'unc-code' }, t('login.totp_code')), code) : null,
    error,
    h('div', { class: 'actions' },
      h('button', { class: 'btn', type: 'button', onclick: close }, t('common.cancel')),
      confirmNeeded && hasPasskey ? h('button', { class: 'btn' + (code ? '' : ' primary'), type: 'button', onclick: withPasskey }, t('confirm.with_passkey')) : null,
      !confirmNeeded || code ? h('button', { class: 'btn primary', type: 'submit' }, confirmNeeded ? t('confirm.with_code') : t('keys.create_short')) : null));
    return form;
  });
}

function keysManageCard(title, keys, own) {
  const hide = h('input', { type: 'checkbox', id: 'hide-revoked', checked: state.hideRevoked ?? true });
  const revoked = keys.filter((k) => k.revoked).length;
  const body = h('tbody', {});
  const pages = pager('keys.own', (part) => body.replaceChildren(...part.map(row)));
  function update(fromStart) {
    state.hideRevoked = hide.checked;
    pages.set(keys.filter((k) => !hide.checked || !k.revoked), fromStart);
  }
  function row(k) {
    return h('tr', { class: k.revoked ? 'dim' : null },
      h('td', { class: 'mono' }, k.name, uncTag(k.uncensored)), own ? null : h('td', { class: 'mono' }, k.owner || '–'),
      h('td', { class: 'mono muted' }, k.prefix + '…'), h('td', {}, quotaLabel(k)),
      h('td', { class: 'num' }, tokens(tok(k.usage.month))), h('td', { class: 'num' }, num(k.usage.month.requests)),
      h('td', {}, keyState(k)),
      h('td', {}, k.revoked ? null : h('div', { class: 'actions' },
        own && !k.recording ? h('button', { class: 'btn small', type: 'button', onclick: () => startRecording(k) }, t('rec.start')) : null,
        own && k.recording ? h('button', { class: 'btn small', type: 'button', onclick: () => act(() => api('POST', '/recordings/stop', { key_id: k.id }), t('rec.stopped')) }, t('rec.stop')) : null,
        h('button', { class: 'btn small danger', type: 'button', onclick: () => revokeKey(k) }, t('keys.revoke')))));
  }
  hide.addEventListener('change', () => update(true));
  update();
  return h('section', { class: 'card' },
    h('div', { class: 'card-head' }, h('h2', {}, title),
      revoked ? h('label', { class: 'check', for: 'hide-revoked' }, hide, t('keys.hide_revoked', { n: revoked })) : null),
    keys.length ? h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('col.name')), own ? null : h('th', {}, t('col.owner')), h('th', {}, t('col.key')), h('th', {}, t('col.quota')),
        h('th', { class: 'num' }, t('col.tokens_month')), h('th', { class: 'num' }, t('col.requests_month')), h('th', {}, t('col.status')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
      body)) : null,
    keys.length ? pages.nav : h('p', { class: 'empty' }, t('keys.none_short')));
}

/** Keys anderer Personen mit Suche: für Lecturer die gegen ihre Kontingente, für Administratoren alle */
async function keysAdminPage(mode) {
  const [keys, quotas] = await Promise.all([api('GET', '/keys'), api('GET', '/quotas')]);
  const me = state.me.user;
  const ownQuotaIds = new Set(quotas.filter((q) => q.owner_id === me.id).map((q) => q.id));
  const list = keys.filter((k) => k.user_id !== me.id && (mode === 'admin' || (k.quota && ownQuotaIds.has(k.quota.id))));
  const search = h('input', { type: 'search', class: 'field', placeholder: t('keys.search_placeholder'), 'aria-label': t('keys.search'), value: state.keySearch || '' });
  const showRevoked = h('input', { type: 'checkbox', id: 'show-revoked', checked: state.keyShowRevoked });
  const body = h('tbody', {});
  const count = h('span', { class: 'muted' });
  const pages = pager('keys.' + mode, (part) => body.replaceChildren(...part.map((k) => h('tr', { class: k.revoked ? 'dim' : null },
    h('td', { class: 'mono' }, k.name, uncTag(k.uncensored)), h('td', { class: 'mono' }, k.owner || '–'), h('td', { class: 'mono muted' }, k.prefix + '…'),
    h('td', {}, quotaLabel(k)), h('td', { class: 'num' }, tokens(tok(k.usage.month))), h('td', {}, keyState(k)),
    h('td', {}, k.revoked ? null : h('div', { class: 'actions' }, h('button', { class: 'btn small danger', type: 'button', onclick: () => revokeKey(k) }, t('keys.revoke'))))))));
  function update(fromStart) {
    state.keySearch = search.value;
    state.keyShowRevoked = showRevoked.checked;
    const q = search.value.trim().toLowerCase();
    const shown = list.filter((k) => (showRevoked.checked || !k.revoked)
      && (!q || [k.name, k.owner, k.prefix, k.quota && k.quota.name, k.uncensored ? t('unc.tag') : null].some((v) => v && v.toLowerCase().includes(q))));
    pages.set(shown, fromStart);
    count.textContent = t('keys.count', { shown: num(shown.length), total: num(list.length) });
  }
  search.addEventListener('input', () => update(true));
  showRevoked.addEventListener('change', () => update(true));
  update();
  const admin = mode === 'admin';
  return h('div', { class: 'stack' },
    head(admin ? t('section.admin') : t('section.teaching'), admin ? t('page.allkeys') : t('page.groupkeys'),
      admin ? t('keys.admin_sub') : t('keys.lecturer_sub')),
    h('section', { class: 'card' },
      h('div', { class: 'toolbar' }, search, h('label', { class: 'check', for: 'show-revoked' }, showRevoked, t('keys.show_revoked')), count),
      h('div', { class: 'table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, h('th', {}, t('col.name')), h('th', {}, t('col.owner')), h('th', {}, t('col.key')), h('th', {}, t('col.quota')),
          h('th', { class: 'num' }, t('col.tokens_month')), h('th', {}, t('col.status')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
        body)),
      pages.nav));
}

function revokeKey(k) {
  if (!confirm(t('keys.revoke_confirm', { name: k.name }))) return;
  act(() => api('DELETE', '/keys/' + k.id), t('keys.revoked_ok', { name: k.name }));
}

function startRecording(k) {
  const answer = prompt(t('rec.prompt', { name: k.name }), '20');
  if (!answer) return;
  act(() => api('POST', '/recordings', { key_id: k.id, count: Number(answer) }), t('rec.started'));
}

function recordingsCard(recordings, keys) {
  const keyLabel = (id) => {
    const k = keys.find((x) => x.id === id);
    return k ? [h('span', { class: 'mono' }, k.name), ' ', h('span', { class: 'mono muted' }, '(' + k.prefix + '…)')] : '#' + id;
  };
  // Vergangen: läuft nicht mehr und hat keine Daten mehr zum Herunterladen
  const past = (r) => r.phase !== 'recording' && r.phase !== 'ready';
  const pastCount = recordings.filter(past).length;
  const hide = h('input', { type: 'checkbox', id: 'hide-past-recordings', checked: state.hidePastRecordings ?? true });
  const body = h('tbody', {});
  const empty = h('p', { class: 'empty' });
  const pages = pager('recordings', (part) => body.replaceChildren(...part.map((r) => h('tr', { class: past(r) ? 'dim' : null },
      h('td', { class: 'mono' }, r.id), h('td', {}, keyLabel(r.key_id)), h('td', { class: 'num' }, r.written + ' / ' + r.count),
      h('td', {}, r.state), h('td', { class: 'muted' }, r.end_reason || '–'),
      h('td', {}, r.phase === 'ready' ? h('a', { class: 'btn small primary', href: '/omega/api/recordings/' + r.id + '/download', download: t('rec.filename', { id: r.id }), onclick: () => setTimeout(render, 1500) }, t('rec.download')) : null)))));
  function update(fromStart) {
    state.hidePastRecordings = hide.checked;
    const shown = recordings.slice().reverse().filter((r) => !hide.checked || !past(r));
    pages.set(shown, fromStart);
    empty.hidden = shown.length > 0;
    empty.textContent = recordings.length ? t('rec.none_current') : t('rec.none');
    table.hidden = !shown.length;
  }
  const table = h('div', { class: 'table-wrap' }, h('table', {},
    h('thead', {}, h('tr', {}, h('th', {}, t('col.no')), h('th', {}, t('col.key')), h('th', { class: 'num' }, t('rec.entries')), h('th', {}, t('cal.state')), h('th', {}, t('rec.end')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
    body));
  hide.addEventListener('change', () => update(true));
  update();
  return h('section', { class: 'card' },
    h('div', { class: 'card-head' }, h('h2', {}, t('rec.title')),
      pastCount ? h('label', { class: 'check', for: 'hide-past-recordings' }, hide, t('rec.hide_past', { n: pastCount })) : null),
    h('span', { class: 'hint' }, t('rec.hint')),
    table, pages.nav, empty);
}

// ---------- Anwendungen ----------

/** Konfigurationen für Anwendungen, die über die OpenAI-API des Proxys arbeiten. `file` ist der
 *  Name beim Herunterladen, `render` erzeugt den Inhalt aus Basis-URL, Modell und Platzhalter
 *  für den Key. Werte gehen über JSON.stringify hinein: so bleiben Namen mit : oder / in YAML
 *  und JSON gültig. Beschreibung und Anleitung stehen in den Sprachdateien (apps.<id>.desc/how). */
const APPS = [
  { id: 'openwebui', name: 'Open WebUI', file: 'docker-compose.yml', render: (base, model, key) => [
    'services:',
    '  open-webui:',
    '    image: ghcr.io/open-webui/open-webui:main',
    '    ports:',
    '      - "3000:8080"',
    '    environment:',
    '      OPENAI_API_BASE_URL: ' + JSON.stringify(base),
    '      OPENAI_API_KEY: ' + JSON.stringify(key),
    '      ENABLE_OLLAMA_API: "false"',
    '      DEFAULT_MODELS: ' + JSON.stringify(model),
    '    volumes:',
    '      - open-webui:/app/backend/data',
    '    restart: unless-stopped',
    '',
    'volumes:',
    '  open-webui:',
  ] },
  { id: 'continue', name: 'Continue', file: 'config.yaml', render: (base, model, key) => [
    'name: "Omega AI Proxy"',
    'version: 1.0.0',
    'schema: v1',
    'models:',
    '  - name: ' + JSON.stringify(model),
    '    provider: openai',
    '    model: ' + JSON.stringify(model),
    '    apiBase: ' + JSON.stringify(base),
    '    apiKey: ' + JSON.stringify(key),
    '    roles:',
    '      - chat',
    '      - edit',
    '      - apply',
  ] },
  { id: 'aider', name: 'Aider', file: 'aider.conf.yml', render: (base, model, key) => [
    'openai-api-base: ' + JSON.stringify(base),
    'openai-api-key: ' + JSON.stringify(key),
    // Aider (LiteLLM) schickt den Namen nach "openai/" unverändert an die API
    'model: ' + JSON.stringify('openai/' + model),
  ] },
  { id: 'opencode', name: 'opencode', file: 'opencode.json', render: (base, model, key) => JSON.stringify({
    $schema: 'https://opencode.ai/config.json',
    provider: {
      omega: {
        npm: '@ai-sdk/openai-compatible',
        name: 'Omega AI Proxy',
        options: { baseURL: base, apiKey: key },
        models: { [model]: { name: model } },
      },
    },
    model: 'omega/' + model,
  }, null, 2).split('\n') },
  { id: 'librechat', name: 'LibreChat', file: 'librechat.yaml', render: (base, model, key) => [
    'version: 1.2.1',
    'endpoints:',
    '  custom:',
    '    - name: "Omega AI Proxy"',
    '      apiKey: ' + JSON.stringify(key),
    '      baseURL: ' + JSON.stringify(base),
    '      models:',
    '        default: [' + JSON.stringify(model) + ']',
    '        fetch: true',
    '      titleConvo: true',
    '      titleModel: ' + JSON.stringify(model),
    '      modelDisplayLabel: "Omega"',
  ] },
  { id: 'python', name: 'Python (OpenAI SDK)', file: 'omega_beispiel.py', render: (base, model, key) => [
    'from openai import OpenAI',
    '',
    'client = OpenAI(base_url=' + JSON.stringify(base) + ', api_key=' + JSON.stringify(key) + ')',
    '',
    'response = client.chat.completions.create(',
    '    model=' + JSON.stringify(model) + ',',
    '    messages=[{"role": "user", "content": "Hallo!"}],',
    ')',
    'print(response.choices[0].message.content)',
  ] },
  { id: 'curl', name: 'curl', file: 'omega-test.sh', render: (base, model, key) => [
    'curl -sS ' + base + '/chat/completions \\',
    '  -H ' + shellQuote('Authorization: Bearer ' + key) + ' \\',
    '  -H "Content-Type: application/json" \\',
    '  -d ' + shellQuote(JSON.stringify({ model, messages: [{ role: 'user', content: 'Hallo!' }] })),
  ] },
];

/** In einfache Anführungszeichen für die Shell */
function shellQuote(s) {
  return "'" + s.replace(/'/g, "'\\''") + "'";
}

/** Eine Textdatei herunterladen */
function saveText(name, text) {
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
  const a = h('a', { href: url, download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Konfigurationen erzeugen: zuerst die Anwendung, dann das Modell; die Datei zum Ansehen,
 *  Kopieren und Herunterladen, mit einem Platzhalter statt des Keys */
async function appsPage() {
  const models = (await api('GET', '/models')).slice().sort((a, b) => a.id.localeCompare(b.id));
  const base = location.origin + '/openai-api/v1';
  const key = t('apps.key_placeholder');
  const choice = state.apps || (state.apps = { app: APPS[0].id, model: null });
  if (!models.some((m) => m.id === choice.model)) choice.model = models.length ? models[0].id : null;

  const output = h('div', { class: 'stack' });
  const appButtons = h('div', { class: 'app-choices', role: 'radiogroup', 'aria-label': t('apps.step_app') });
  const modelSelect = h('select', { id: 'apps-model', class: 'field mono', disabled: !models.length },
    models.map((m) => h('option', { value: m.id, selected: m.id === choice.model }, m.id + (m.uncensored ? ' · uncensored' : ''))));
  modelSelect.addEventListener('change', () => { choice.model = modelSelect.value; show(); });

  function show() {
    for (const b of appButtons.children) {
      const on = b.dataset.app === choice.app;
      b.classList.toggle('on', on);
      b.setAttribute('aria-checked', String(on));
    }
    const app = APPS.find((a) => a.id === choice.app);
    if (!choice.model) {
      output.replaceChildren(h('p', { class: 'empty' }, t('models.none')));
      return;
    }
    const text = app.render(base, choice.model, key).join('\n') + '\n';
    const copyButton = h('button', { class: 'btn', type: 'button', onclick: (e) => copy(text, e.currentTarget) }, t('common.copy'));
    output.replaceChildren(
      h('div', { class: 'card-head' }, h('h2', {}, t('apps.step_config', { app: app.name })), h('span', { class: 'mono muted' }, app.file)),
      h('p', { class: 'muted' }, t('apps.' + app.id + '.how')),
      h('pre', { class: 'settings config', 'aria-label': app.file }, text),
      h('div', { class: 'actions' },
        h('button', { class: 'btn primary', type: 'button', onclick: () => saveText(app.file, text) }, t('common.download')),
        copyButton),
      h('span', { class: 'hint' }, t('apps.replace_key', { key })));
  }

  for (const app of APPS) {
    appButtons.append(h('button', { class: 'app-choice', type: 'button', role: 'radio', 'data-app': app.id,
      onclick: () => { choice.app = app.id; show(); } },
    h('b', {}, app.name), h('span', { class: 'hint' }, t('apps.' + app.id + '.desc'))));
  }
  show();

  return h('div', { class: 'stack' },
    head(t('section.personal'), t('page.apps'), t('apps.sub')),
    h('section', { class: 'card' }, h('h2', {}, t('apps.step_app')), appButtons),
    h('section', { class: 'card' }, h('h2', {}, t('apps.step_model')),
      h('div', { class: 'field-group' }, h('label', { for: 'apps-model' }, t('col.model')), modelSelect),
      h('span', { class: 'hint' }, t('apps.model_hint', { base }))),
    h('section', { class: 'card' }, output),
    h('p', { class: 'hint' }, tx('apps.need_key', { link: h('a', { href: '#/keys' }, t('page.keys')) })));
}

/** Die Endpunkte zum Kopieren, unter jedem aufklappbar die Modelle, die er anbietet */
function endpointsCard(models) {
  const base = location.origin;
  // Zuerst die OpenAI-API über alle Engines; dort heißen die Modelle engine/modell
  const rows = [['all', t('endpoints.all') + ' (' + t('endpoints.openai') + ')'], ['ollama', 'Ollama'], ['llamacpp', 'llama.cpp (' + t('endpoints.openai') + ')'], ['vllm', 'vLLM (' + t('endpoints.openai') + ')']];
  // Filter nach Modalität, gemeinsam für alle Listen; angeboten wird nur, was es gibt
  const filters = MODEL_FILTERS.filter(([key, fits]) => key === 'all' || models.some(fits));
  if (!filters.some(([key]) => key === state.modelFilter)) state.modelFilter = 'all';
  const redraws = [];
  const list = (engine) => {
    const all = engine === 'all';
    const of = models.filter((m) => all || m.engine === engine).sort((a, b) => (all ? a.id.localeCompare(b.id) : a.model.localeCompare(b.model)));
    const ul = h('ul', { class: 'model-list' });
    const summary = h('summary', {});
    const chips = filters.length > 2 ? h('div', { class: 'model-filters', role: 'group', 'aria-label': t('endpoints.filter') },
      h('span', { class: 'hint' }, t('endpoints.show')),
      filters.map(([key]) => h('button', { type: 'button', class: 'fchip', 'data-filter': key,
        onclick: () => { state.modelFilter = key; redraws.forEach((r) => r()); } }, t('endpoints.filter_' + key)))) : null;
    const empty = h('p', { class: 'empty' }, of.length ? t('endpoints.filter_none') : t('models.none'));
    const draw = () => {
      const fits = MODEL_FILTERS.find(([key]) => key === state.modelFilter)[1];
      const shown = of.filter(fits);
      summary.textContent = shown.length === of.length ? tn('endpoints.models', of.length) : t('common.of', { a: num(shown.length), b: tn('endpoints.models', of.length) });
      if (chips) for (const b of chips.querySelectorAll('.fchip')) b.setAttribute('aria-pressed', String(b.dataset.filter === state.modelFilter));
      ul.replaceChildren(...shown.map((m) => h('li', {},
        h('div', { class: 'mname' }, h('span', { class: 'mono' }, all ? m.id : m.model, uncTag(m.uncensored)),
          m.purpose ? h('span', { class: 'purpose' }, m.purpose) : null),
        modalityIcons(m),
        h('span', { class: 'hint nodes' }, m.nodes.join(', ')), h('span', { class: 'hint mono size', title: sizeTip(m) }, modelSize(m)))));
      ul.hidden = !shown.length;
      empty.hidden = shown.length > 0;
    };
    redraws.push(draw);
    draw();
    return h('details', { class: 'endpoint-models' }, summary, of.length ? chips : null, ul, empty);
  };
  return h('section', { class: 'card' }, h('h2', {}, t('endpoints.title')),
    h('div', { class: 'table-wrap' }, h('table', {}, h('tbody', {}, rows.flatMap(([engine, name]) => {
      const url = base + endpointPath(engine);
      return [
        h('tr', { class: 'endpoint' },
          h('td', {}, name), h('td', { class: 'mono' }, url),
          h('td', {}, h('button', { class: 'btn small', type: 'button', onclick: (e) => copy(url, e.currentTarget) }, t('common.copy')))),
        h('tr', {}, h('td', { colspan: 3 }, list(engine))),
      ];
    })))),
    models.length ? h('div', { class: 'legend' }, INPUTS.concat('embedding', 'score').map((m) => h('span', {}, modIcon(m), modName(m))),
      h('span', {}, h('span', { class: 'mod unknown', 'aria-hidden': 'true' }, '?'), t('mod.unknown_short')), h('span', {}, t('mod.legend'))) : null,
    h('span', { class: 'hint' }, t('endpoints.all_names')),
    h('span', { class: 'hint' }, t('endpoints.which_models')
      + (uncensoredInfo().sees ? ' ' + t('endpoints.uncensored') : '')),
    h('span', { class: 'hint' }, t('endpoints.bearer')));
}

async function copy(text, button) {
  try {
    await navigator.clipboard.writeText(text);
    button.textContent = t('common.copied');
  } catch {
    button.textContent = t('common.copy_manually');
  }
}

// ---------- Konto ----------

/** Ob [auth] ein Anmeldeverfahren erlaubt (passkey, totp, magic_link, password) */
const authAllows = (m) => !!(state.me && state.me.auth && state.me.auth.methods.includes(m));

/** Schlüssel in Vierergruppen, leichter abzutippen */
const groupKey = (k) => k.replace(/(.{4})/g, '$1 ').trim();

/** Anmeldung mit Passkeys und Authenticator-App einrichten */
function signInCards(methods) {
  const passkeyForm = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const name = formData(passkeyForm).name;
      act(async () => {
        const start = await api('POST', '/me/passkeys/start', { name });
        let credential;
        try { credential = await createPasskey(start.options); } catch (err) { throw new Error(passkeyError(err)); }
        await api('POST', '/me/passkeys/finish', { id: start.id, credential });
      }, t('passkey.created', { name }));
    },
  },
  h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'pk-name' }, t('col.name')),
    h('input', { id: 'pk-name', name: 'name', class: 'field', required: true, placeholder: t('passkey.name_placeholder') }))),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit', disabled: !passkeysSupported() }, t('passkey.add'))),
  passkeysSupported() ? null : h('span', { class: 'hint' }, t('login.hint_no_passkey')));
  const passkeys = !authAllows('passkey') ? null : h('section', { class: 'card grow' }, h('h2', {}, t('passkey.title')),
    h('p', { class: 'muted' }, t('passkey.intro')),
    methods.passkeys.length ? h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('col.name')), h('th', {}, t('col.created')), h('th', {}, t('col.last_used')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
      h('tbody', {}, methods.passkeys.map((pk) => h('tr', {},
        h('td', {}, pk.name), h('td', {}, when(pk.created_at)), h('td', {}, pk.last_used_at ? when(pk.last_used_at) : '–'),
        h('td', {}, h('button', { class: 'btn small danger', type: 'button', onclick: () => {
          if (confirm(t('passkey.remove_confirm', { name: pk.name }))) act(() => api('DELETE', '/me/passkeys/' + pk.id), t('passkey.removed'));
        } }, t('common.remove'))))))))
      : h('p', { class: 'empty' }, t('passkey.none')),
    passkeyForm);

  const totp = h('section', { class: 'card grow' }, h('h2', {}, t('totp.title')));
  const intro = h('p', { class: 'muted' }, t('totp.intro'));
  function overview() {
    totp.replaceChildren(totp.firstChild, intro, methods.totp
      ? h('div', { class: 'actions' }, h('span', { class: 'chip good' }, t('totp.active')),
        h('button', { class: 'btn danger', type: 'button', onclick: () => {
          if (confirm(t('totp.remove_confirm'))) act(() => api('DELETE', '/me/totp'), t('totp.removed'));
        } }, t('common.remove')))
      : h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'button', onclick: setup }, t('totp.setup'))));
  }
  async function setup() {
    let s;
    try { s = await api('POST', '/me/totp'); } catch (e) { state.flash = { kind: 'error', text: e.message }; return render(); }
    const qr = h('div', { class: 'qr', role: 'img', 'aria-label': t('totp.qr') });
    qr.innerHTML = s.qr_svg; // vom Server erzeugt, enthält nur den QR-Code
    const key = h('code', { class: 'mono secret' }, groupKey(s.secret));
    const problem = h('div', { class: 'notice error', role: 'alert', hidden: true });
    const confirmForm = h('form', {
      onsubmit: async (e) => {
        e.preventDefault();
        const input = confirmForm.querySelector('#totp-code');
        try {
          await api('POST', '/me/totp/confirm', { code: input.value });
        } catch (err) {
          // QR-Code und Schlüssel bleiben stehen, damit der Eintrag in der App weiter passt
          problem.textContent = err.message;
          problem.hidden = false;
          input.value = '';
          input.focus();
          return;
        }
        state.flash = { kind: 'ok', text: t('totp.done') };
        render();
      },
    },
    problem,
    h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'totp-code' }, t('totp.step3')),
      h('input', { id: 'totp-code', name: 'code', class: 'field mono', inputmode: 'numeric', autocomplete: 'one-time-code', required: true, maxlength: 7, placeholder: '123456' }))),
    h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('common.confirm')), h('button', { class: 'btn', type: 'button', onclick: overview }, t('common.cancel'))));
    totp.replaceChildren(totp.firstChild,
      h('p', {}, t('totp.step1')),
      qr,
      h('p', {}, t('totp.step2')),
      h('div', { class: 'actions' }, key, h('button', { class: 'btn small', type: 'button', onclick: (e) => copy(s.secret, e.currentTarget) }, t('common.copy'))),
      confirmForm);
    totp.querySelector('#totp-code').focus();
  }
  if (!authAllows('totp')) return passkeys ? h('div', { class: 'row top' }, passkeys) : null;
  overview();
  return h('div', { class: 'row top' }, passkeys, totp);
}

/** Wiederherstellungscodes anzeigen und als Textdatei anbieten; onSaved nach dem Herunterladen */
function recoveryCodesBox(codes, onSaved) {
  const download = () => {
    const text = t('recovery.file_head', { name: state.me.user.username }) + '\n'
      + t('recovery.file_created', { date: new Date().toLocaleString(loc()) }) + '\n\n'
      + t('recovery.file_text') + '\n\n'
      + codes.join('\n') + '\n';
    const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
    const a = h('a', { href: url, download: t('recovery.filename', { name: state.me.user.username }) });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    onSaved();
  };
  return h('div', { class: 'stack small' },
    h('ol', { class: 'recovery-codes mono' }, codes.map((c) => h('li', {}, c))),
    h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'button', onclick: download }, t('common.download')),
      h('button', { class: 'btn', type: 'button', onclick: (e) => copy(codes.join('\n'), e.currentTarget) }, t('common.copy'))));
}

/** Registrierung: Passkey oder Authenticator-App einrichten, dann die Wiederherstellungscodes sichern */
async function enrollPage() {
  const methods = await api('GET', '/me/auth');
  const has = (authAllows('totp') && methods.totp) || (authAllows('passkey') && methods.passkeys.length > 0);
  const both = authAllows('passkey') && authAllows('totp');
  const which = both ? 'both' : authAllows('passkey') ? 'passkey' : 'totp';
  const what = t('enroll.step1.' + which);
  const step = (n, title, active, done) => h('li', { class: (active ? 'on' : '') + (done ? ' done' : '') }, h('span', { class: 'step-n' }, done ? '✓' : n), title);
  const steps = h('ol', { class: 'steps' },
    step(1, what, !has, has),
    step(2, t('enroll.step2'), has, false));
  const top = head(t('enroll.doc_title'), t('enroll.welcome', { name: state.me.user.username }),
    t('enroll.sub.' + which),
    h('button', { class: 'btn', type: 'button', onclick: logout }, t('nav.logout')));
  if (!has) {
    return h('div', { class: 'stack' }, top, steps,
      h('p', {}, t('enroll.choose.' + which)),
      signInCards(methods));
  }
  // Codes einmal je Besuch der Seite erzeugen; neu laden erzeugt neue, die alten gelten dann nicht mehr
  if (!state.enrollCodes) {
    try { state.enrollCodes = (await api('POST', '/me/recovery-codes')).codes; } catch (e) { return h('div', { class: 'stack' }, top, steps, h('div', { class: 'notice error' }, e.message)); }
  }
  const proceed = h('button', { class: 'btn primary', type: 'button', disabled: true, onclick: async () => {
    try {
      await api('POST', '/me/enroll/finish');
    } catch (e) {
      state.flash = { kind: 'error', text: e.message };
      return render();
    }
    state.enrollCodes = null;
    state.me = await api('GET', '/me');
    state.flash = { kind: 'ok', text: t('enroll.done') };
    afterLogin();
  } }, t('common.continue'));
  const waiting = h('span', { class: 'hint' }, t('enroll.waiting'));
  return h('div', { class: 'stack' }, top, steps,
    h('section', { class: 'card' }, h('h2', {}, t('recovery.title')),
      h('p', { class: 'muted' }, t('recovery.enroll_intro')),
      recoveryCodesBox(state.enrollCodes, () => { proceed.disabled = false; waiting.hidden = true; }),
      h('div', { class: 'actions' }, proceed, waiting)));
}

/** Wiederherstellungscodes auf der Kontoseite: wie viele übrig sind, neue erzeugen */
function recoveryCard(methods) {
  if (!authAllows('passkey') && !authAllows('totp')) return null;
  const card = h('section', { class: 'card' }, h('h2', {}, t('recovery.title')));
  const has = (authAllows('totp') && methods.totp) || (authAllows('passkey') && methods.passkeys.length > 0);
  const renew = h('button', { class: 'btn', type: 'button', disabled: !has, onclick: async () => {
    if (methods.recovery_codes && !confirm(t('recovery.renew_confirm'))) return;
    let codes;
    try { codes = (await api('POST', '/me/recovery-codes')).codes; } catch (e) { state.flash = { kind: 'error', text: e.message }; return render(); }
    card.replaceChildren(card.firstChild,
      h('p', { class: 'muted' }, t('recovery.new_codes')),
      recoveryCodesBox(codes, () => {}),
      h('div', { class: 'actions' }, h('button', { class: 'btn', type: 'button', onclick: () => render() }, t('common.done'))));
  } }, t('recovery.renew'));
  card.append(
    h('p', { class: 'muted' }, t('recovery.intro')),
    h('div', { class: 'actions' },
      h('span', { class: 'chip' + (methods.recovery_codes > 2 ? ' good' : ' bad') }, t('recovery.left', { n: methods.recovery_codes })),
      renew));
  return card;
}

async function accountPage() {
  const [sessions, methods] = await Promise.all([api('GET', '/sessions'), api('GET', '/me/auth')]);
  const u = state.me.user;
  return accountContent(u, sessions, methods);
}

/** Eigenes Passwort ändern; ohne bisheriges (etwa nach dem Zurücksetzen) festlegen */
function passwordCard(u) {
  const has = state.me.has_password;
  // Wer aus dem Verzeichnis kommt und kein eigenes Passwort hat, ändert es dort
  if (!has && (u.source === 'ldap' || !authAllows('password'))) return null;
  const min = (state.me.auth && state.me.auth.min_password_length) || 10;
  const current = h('input', { id: 'pw-old', type: 'password', class: 'field', autocomplete: 'current-password', required: true });
  const pw = h('input', { id: 'pw', type: 'password', class: 'field', autocomplete: 'new-password', required: true, minlength: min });
  const pw2 = h('input', { id: 'pw2', type: 'password', class: 'field', autocomplete: 'new-password', required: true, minlength: min });
  const match = () => pw2.setCustomValidity(pw2.value && pw.value !== pw2.value ? t('password.mismatch') : '');
  pw.addEventListener('input', match);
  pw2.addEventListener('input', match);
  const form = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      match();
      if (pw.value !== pw2.value) return;
      act(() => api('POST', '/me/password', { password: pw.value, current: has ? current.value : undefined }),
        t(has ? 'password.changed_others' : 'password.set_others'));
    },
  },
  h('div', { class: 'fields' },
    has ? h('div', { class: 'field-group' }, h('label', { for: 'pw-old' }, t('password.current')), current) : null,
    h('div', { class: 'field-group' }, h('label', { for: 'pw' }, t('password.new')), pw),
    h('div', { class: 'field-group' }, h('label', { for: 'pw2' }, t('password.new_again')), pw2)),
  h('div', { class: 'actions' }, h('button', { class: 'btn', type: 'submit' }, has ? t('password.change') : t('password.set'))),
  h('span', { class: 'hint' }, t('password.min', { n: min })));
  return h('section', { class: 'card grow' }, h('h2', {}, t('login.password')),
    authAllows('password') ? null : h('p', { class: 'hint' }, t('password.first_only')),
    form);
}

function accountContent(u, sessions, methods) {
  return h('div', { class: 'stack' },
    head(t('section.personal'), t('page.account')),
    h('div', { class: 'row top' },
      h('section', { class: 'card grow' }, h('h2', {}, t('account.title')),
        h('table', {}, h('tbody', {},
          h('tr', {}, h('td', { class: 'muted' }, t('login.username')), h('td', { class: 'mono' }, u.username)),
          h('tr', {}, h('td', { class: 'muted' }, t('col.role')), h('td', {}, ROLE[u.role])),
          h('tr', {}, h('td', { class: 'muted' }, t('col.email')), h('td', {}, u.email || '–')),
          h('tr', {}, h('td', { class: 'muted' }, t('col.groups')), h('td', { class: 'wrap' }, state.me.groups.join(', ') || '–'))))),
      h('section', { class: 'card grow' }, h('h2', {}, t('account.display')),
        h('p', { class: 'hint' }, t('account.display_hint')),
        segmented('theme', [['dark', t('account.theme_dark')], ['light', t('account.theme_light')]], state.me.theme === 'light' ? 'light' : 'dark',
          (v) => act(async () => { await api('PUT', '/me/theme', { theme: v }); state.me.theme = v; })),
        languageSetting()),
      passwordCard(u)),
    signInCards(methods),
    recoveryCard(methods),
    h('section', { class: 'card' }, h('h2', {}, t('account.gdpr_title')),
      h('p', { class: 'muted' }, t('account.gdpr_text')),
      h('div', { class: 'actions' },
        h('a', { class: 'btn', href: '/omega/api/me/gdpr/report', target: '_blank', rel: 'noopener' }, t('account.gdpr_button')))),
    h('section', { class: 'card' }, h('h2', {}, t('sessions.title')),
      pagedTable('sessions', sessions.slice().reverse(),
        h('tr', {}, h('th', {}, t('sessions.session')), h('th', {}, t('col.created')), h('th', {}, t('sessions.valid_until')), h('th', {}, t('cal.note')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions')))),
        (s) => h('tr', { class: s.revoked ? 'dim' : null },
          h('td', { class: 'mono' }, s.prefix + '…'), h('td', {}, when(s.created_at)), h('td', {}, s.revoked ? t('key.revoked') : when(s.expires_at)), h('td', {}, s.note),
          h('td', {}, s.revoked ? null : h('button', { class: 'btn small danger', type: 'button', onclick: () => act(() => api('DELETE', '/sessions/' + s.id), t('sessions.ended')) }, t('sessions.end')))))));
}

/** Sprache des Kontos: eine eigene oder die der Installation; gilt für Oberfläche und Mails */
function languageSetting() {
  const languages = state.me.languages || [];
  if (languages.length < 2) return null;
  const install = languages.find((l) => l.code === state.me.install_language);
  const select = h('select', { id: 'account-lang', class: 'field', onchange: (e) => act(async () => {
    const language = e.target.value || null;
    const me = await api('PUT', '/me/language', { language });
    state.me.language = me.language;
    state.me.language_setting = language;
    await useLanguage(me.language);
  }, () => t('lang.saved')) },
    h('option', { value: '', selected: !state.me.language_setting }, t('lang.install_default', { name: install ? install.name : state.me.install_language })),
    languages.map((l) => h('option', { value: l.code, selected: l.code === state.me.language_setting, lang: l.code }, l.name)));
  return h('div', { class: 'field-group' }, h('label', { for: 'account-lang' }, t('lang.label')), select, h('span', { class: 'hint' }, t('lang.hint')));
}

// ---------- Gruppen & Kontingente ----------

async function groupsPage() {
  const [groups, quotas, models] = await Promise.all([api('GET', '/groups'), api('GET', '/quotas'), api('GET', '/models')]);
  const me = state.me.user;
  const own = groups.filter((g) => g.owner_id === me.id);
  const ownQuotas = quotas.filter((q) => q.owner_id === me.id);
  const groupForm = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const d = formData(groupForm);
      act(async () => { await api('POST', '/groups', { name: d.name }); go('group/' + encodeURIComponent(d.name)); }, t('groups.created', { name: d.name }));
    },
  },
  h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'group-name' }, t('groups.name')),
    h('input', { id: 'group-name', name: 'name', class: 'field mono', required: true, placeholder: t('groups.name_placeholder') }))),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('groups.create'))));
  return h('div', { class: 'stack' },
    head(t('section.teaching'), t('page.groups'), t('groups.sub')),
    h('div', { class: 'row top' },
      h('section', { class: 'card grow' }, h('h2', {}, t('groups.mine')), groupsTable('groups.own', own, false)),
      h('section', { class: 'card grow' }, h('h2', {}, t('groups.new')), groupForm)),
    h('section', { class: 'card' }, h('h2', {}, t('overview.my_quotas')), quotasTable('quotas.own', ownQuotas, false)),
    quotaForm(own, null, models));
}

function groupsTable(key, groups, showOwner) {
  return groups.length ? pagedTable(key, groups,
    h('tr', {}, h('th', {}, t('col.group')), h('th', { class: 'num' }, t('groups.members')), showOwner ? h('th', {}, t('groups.managed_by')) : null),
    (g) => h('tr', {},
      h('td', {}, h('a', { class: 'mono', href: '#/group/' + encodeURIComponent(g.name) }, g.name)), h('td', { class: 'num' }, g.members),
      showOwner ? h('td', { class: 'mono' }, g.owner || '–') : null))
    : h('p', { class: 'empty' }, t('groups.none'));
}

/** Gruppen und Kontingente anderer, etwa wenn eine Lehrkraft krank ist (Administratoren) */
async function allGroupsPage() {
  const [groups, quotas, models] = await Promise.all([api('GET', '/groups'), api('GET', '/quotas'), api('GET', '/models')]);
  const me = state.me.user;
  const others = groups.filter((g) => g.owner_id !== me.id);
  const otherQuotas = quotas.filter((q) => q.owner_id !== me.id);
  const search = h('input', { type: 'search', class: 'field', placeholder: t('groups.search_placeholder'), 'aria-label': t('groups.search') });
  const tableWrap = h('div', {});
  function update(fromStart) {
    const q = search.value.trim().toLowerCase();
    if (fromStart) state.pages['groups.all'] = 0;
    tableWrap.replaceChildren(...groupsTable('groups.all', others.filter((g) => !q || g.name.toLowerCase().includes(q) || (g.owner || '').toLowerCase().includes(q)), true));
  }
  search.addEventListener('input', () => update(true));
  update();
  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.allgroups'), t('groups.all_sub')),
    h('section', { class: 'card' }, h('h2', {}, t('col.groups')), h('div', { class: 'toolbar' }, search), tableWrap),
    h('section', { class: 'card' }, h('h2', {}, t('overview.quotas')), quotasTable('quotas.all', otherQuotas, true)),
    quotaForm(others, null, models));
}

function quotasTable(key, quotas, showOwner) {
  return quotas.length ? pagedTable(key, quotas,
    h('tr', {}, h('th', {}, t('col.quota')), h('th', {}, t('col.assigned')), showOwner ? h('th', {}, t('col.by')) : null, h('th', {}, t('quota.limits')), h('th', { class: 'num' }, t('keys.title'))),
    (q) => h('tr', {},
      h('td', {}, h('a', { href: '#/quota/' + q.id }, q.name), uncTag(q.uncensored)), h('td', {}, q.target || '–'), showOwner ? h('td', { class: 'mono' }, q.owner || '–') : null,
      h('td', { class: 'wrap' }, q.describe), h('td', { class: 'num' }, q.keys)))
    : h('p', { class: 'empty' }, t('quota.none'));
}

/** Formular für ein neues Kontingent, für eine feste Gruppe oder mit Auswahl */
function quotaForm(groups, fixedGroup, models) {
  const limit = (name, label) => h('div', { class: 'field-group' }, h('label', { for: 'q-' + name }, label),
    h('input', { id: 'q-' + name, name, class: 'field mono', type: 'number', min: 1, inputmode: 'numeric', placeholder: t('key.unlimited') }));
  const days = dayToggles('q-days', WEEKDAYS.map(([code]) => code));
  // Ein uncensored Kontingent gibt nur uncensored Modelle frei, ein normales keine
  const unc = uncensoredInfo();
  let uncensored = false;
  const picker = h('div', { hidden: true });
  const showModels = () => picker.replaceChildren(modelPicker((models || []).filter((m) => !!m.uncensored === uncensored), 'q-model', true));
  showModels();
  const purpose = h('textarea', { id: 'q-purpose', name: 'purpose', class: 'field', rows: 3, minlength: 10,
    placeholder: t('quota.purpose_placeholder') });
  const agree = h('input', { type: 'checkbox', id: 'q-agree' });
  const uncensoredBox = h('div', { class: 'stack small', hidden: true },
    h('div', { class: 'notice uncensored' }, h('b', {}, t('unc.attention') + ' '), unc.notice,
      ' ' + t('quota.unc_notice')),
    h('div', { class: 'field-group' }, h('label', { for: 'q-purpose' }, t('quota.purpose_label')), purpose),
    h('label', { class: 'check', for: 'q-agree' }, agree, t('quota.agree')));
  const kind = unc.may_grant ? h('fieldset', {}, h('legend', {}, t('quota.kind')),
    segmented('q-kind', [['normal', t('quota.kind_normal')], ['uncensored', t('page.uncensored')]], 'normal', (v) => {
      uncensored = v === 'uncensored';
      uncensoredBox.hidden = !uncensored;
      purpose.required = uncensored;
      agree.required = uncensored;
      showModels();
    }),
    uncensoredBox) : null;
  const personInput = h('input', { id: 'q-username', name: 'username', class: 'field mono', placeholder: t('dir.placeholder') });
  const person = h('div', { class: 'field-group', hidden: true }, h('label', { for: 'q-username' }, t('login.username')),
    personInput, directorySuggest(personInput, () => {}));
  const sharing = h('div', { class: 'field-group wide' }, h('span', { class: 'label' }, t('quota.limits_apply')),
    segmented('q-shared', [['each', t('quota.per_person')], ['shared', t('quota.shared')]], 'each'));
  const target = fixedGroup ? null : h('select', { id: 'q-target', name: 'target', class: 'field', onchange: () => {
    person.hidden = target.value !== 'user';
    sharing.hidden = target.value === 'user';
  } },
  groups.map((g) => h('option', { value: 'group:' + g.name }, t('quota.target_group', { name: g.name }))),
  h('option', { value: 'user' }, t('quota.target_person')));
  if (target && !groups.length) { person.hidden = false; sharing.hidden = true; }
  const form = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const d = formData(form);
      const restricted = form.querySelector('input[name="q-models"]:checked').value === 'some';
      const chosen = checkedValues(form, 'q-model');
      if (restricted && !chosen.length) { state.flash = { kind: 'error', text: t('quota.pick_model') }; return render(); }
      const weekly = days.value();
      if (!weekly) { state.flash = { kind: 'error', text: t('quota.pick_day') }; return render(); }
      if (!d.time_start !== !d.time_end) { state.flash = { kind: 'error', text: t('quota.time_both') }; return render(); }
      const time = d.time_start ? d.time_start + '-' + d.time_end : undefined;
      // Alle Tage ohne Uhrzeit heißt: jederzeit
      const always = weekly.split(',').length === 7 && !time;
      const body = {
        name: d.name,
        tokens: { hour: optNum(d.tokens_hour), day: optNum(d.tokens_day), week: optNum(d.tokens_week), month: optNum(d.tokens_month), total: optNum(d.tokens_total) },
        requests: { hour: optNum(d.requests_hour), day: optNum(d.requests_day), week: optNum(d.requests_week), month: optNum(d.requests_month), total: optNum(d.requests_total) },
        models: restricted ? chosen : undefined,
        from: optional(d.valid_from), until: dayAfter(d.valid_until),
        weekly: always ? undefined : weekly, time, note: d.note,
      };
      if (uncensored) {
        body.uncensored = true;
        body.purpose = purpose.value.trim();
      }
      const tgt = fixedGroup || d.target;
      if (tgt.startsWith('group:')) {
        body.group = tgt.slice(6);
        body.shared = form.querySelector('input[name="q-shared"]:checked').value === 'shared';
      } else body.user = d.username;
      act(() => api('POST', '/quotas', body), (q) => t('quota.created', { name: q.name, describe: q.describe }));
    },
  },
  h('div', { class: 'fields' },
    h('div', { class: 'field-group' }, h('label', { for: 'q-name' }, t('col.name')), h('input', { id: 'q-name', name: 'name', class: 'field', required: true, placeholder: t('quota.name_placeholder') })),
    target ? h('div', { class: 'field-group' }, h('label', { for: 'q-target' }, t('quota.assigned_to')), target) : null,
    person, sharing),
  kind,
  h('fieldset', {}, h('legend', {}, t('usage.tokens')), h('div', { class: 'fields' },
    limit('tokens_hour', t('quota.per_hour')), limit('tokens_day', t('quota.per_day')), limit('tokens_week', t('quota.per_week')), limit('tokens_month', t('quota.per_month')), limit('tokens_total', t('quota.in_total')))),
  h('fieldset', {}, h('legend', {}, t('usage.requests')), h('div', { class: 'fields' },
    limit('requests_hour', t('quota.per_hour')), limit('requests_day', t('quota.per_day')), limit('requests_week', t('quota.per_week')), limit('requests_month', t('quota.per_month')), limit('requests_total', t('quota.in_total')))),
  h('fieldset', {}, h('legend', {}, t('quota.models')),
    segmented('q-models', [['all', t('quota.models_all')], ['some', t('quota.models_some')]], 'all', (v) => { picker.hidden = v !== 'some'; }),
    unc.may_grant ? h('span', { class: 'hint' }, t('quota.models_unc_hint')) : null,
    picker),
  h('fieldset', {}, h('legend', {}, t('quota.times')),
    days,
    h('div', { class: 'fields' },
      h('div', { class: 'field-group' }, h('label', { for: 'q-time-start' }, t('common.from')), h('input', { id: 'q-time-start', name: 'time_start', type: 'time', class: 'field mono' })),
      h('div', { class: 'field-group' }, h('label', { for: 'q-time-end' }, t('common.until')), h('input', { id: 'q-time-end', name: 'time_end', type: 'time', class: 'field mono' }))),
    h('span', { class: 'hint' }, t('quota.times_hint'))),
  h('fieldset', {}, h('legend', {}, t('quota.validity')),
    h('div', { class: 'fields' },
      h('div', { class: 'field-group' }, h('label', { for: 'q-valid-from' }, t('quota.valid_from')), h('input', { id: 'q-valid-from', name: 'valid_from', type: 'date', class: 'field mono' })),
      h('div', { class: 'field-group' }, h('label', { for: 'q-valid-until' }, t('quota.valid_until')), h('input', { id: 'q-valid-until', name: 'valid_until', type: 'date', class: 'field mono', max: latestQuotaDay(state.me.quota_max_months) })),
      h('div', { class: 'field-group' }, h('label', { for: 'q-note' }, t('cal.note')), h('input', { id: 'q-note', name: 'note', class: 'field' }))),
    state.me.quota_max_months
      ? h('span', { class: 'hint' }, t('quota.max_months', { n: state.me.quota_max_months }))
      : null),
  h('span', { class: 'hint' }, t('quota.empty_hint')),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('quota.create'))));
  return h('section', { class: 'card' }, h('h2', {}, fixedGroup ? t('quota.new_for_group') : t('quota.new')), form);
}

async function groupPage(name) {
  const [g, models] = await Promise.all([api('GET', '/groups/' + encodeURIComponent(name)), api('GET', '/models')]);
  const back = g.owner_id === state.me.user.id ? '#/groups' : '#/allgroups';
  const members = h('textarea', { id: 'members', name: 'usernames', class: 'field mono', required: true, placeholder: 'mueller\nmeier' });
  const add = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const users = list(formData(add).usernames);
      act(() => api('POST', '/groups/' + encodeURIComponent(name) + '/members', { usernames: users }),
        (r) => r.map((x) => x.username + ': ' + t('groups.added.' + x.result)).join(' · '));
    },
  },
  directoryAdder('members-search', members, '\n'),
  h('div', { class: 'field-group' }, h('label', { for: 'members' }, t('groups.usernames')), members),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('groups.add'))));
  return h('div', { class: 'stack' },
    head(t('groups.page_cap'), g.name, t('groups.managed_by_line', { name: g.owner || '–' }) + ' · ' + tn('groups.member_count', g.members.length),
      h('a', { class: 'btn', href: back }, t('common.back')),
      h('button', { class: 'btn danger', type: 'button', onclick: () => {
        if (confirm(t('groups.delete_confirm', { name: g.name }))) act(async () => { await api('DELETE', '/groups/' + encodeURIComponent(g.name)); location.hash = back; }, t('groups.deleted'));
      } }, t('groups.delete'))),
    h('div', { class: 'row top' },
      h('section', { class: 'card grow' }, h('h2', {}, t('groups.members')),
        g.members.length ? pagedTable('group.members:' + g.name, g.members,
          h('tr', {}, h('th', {}, t('col.user')), h('th', {}, t('cal.state')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions')))),
          (m) => h('tr', {},
            h('td', { class: 'mono' }, m.username),
            h('td', {}, m.state === 'no_account' ? h('span', { class: 'chip' }, t('member.no_account')) : m.state === 'locked' || m.state === 'disabled' ? h('span', { class: 'chip bad' }, t('member.' + m.state)) : ROLE[m.state] || m.state),
            h('td', {}, h('div', { class: 'actions' }, h('button', { class: 'btn small danger', type: 'button', onclick: () => act(() => api('DELETE', '/groups/' + encodeURIComponent(g.name) + '/members/' + encodeURIComponent(m.username)), t('groups.member_removed', { name: m.username })) }, t('common.remove'))))))
          : h('p', { class: 'empty' }, t('groups.no_members'))),
      h('section', { class: 'card grow' }, h('h2', {}, t('groups.add_people')), add,
        h('span', { class: 'hint' }, t('groups.add_hint')))),
    h('section', { class: 'card' }, h('h2', {}, t('groups.quotas')),
      quotasTable('group.quotas:' + g.name, g.quotas.map((q) => ({ ...q, target: t('quota.target_group', { name: g.name }), describe: describeQuota(q), keys: '–' })), false)),
    quotaForm([], 'group:' + g.name, models));
}

function describeQuota(q) {
  const parts = [];
  for (const p of Object.keys(PERIOD)) {
    if (q.tokens[p] != null) parts.push(t('quota.desc_tokens', { n: num(q.tokens[p]), period: PERIOD[p] }));
    if (q.requests[p] != null) parts.push(t('quota.desc_requests', { n: num(q.requests[p]), period: PERIOD[p] }));
  }
  if (q.models) parts.push(t('quota.desc_models', { models: q.models.join(', ') }));
  if (q.uncensored) parts.unshift(t('unc.tag'));
  parts.push(q.shared ? t('quota.shared') : t('quota.per_member'));
  return parts.join('; ');
}

async function quotaPage(id) {
  const q = await api('GET', '/quotas/' + encodeURIComponent(id));
  const manages = atLeast('admin') || q.owner_id === state.me.user.id;
  return h('div', { class: 'stack' },
    head(t('col.quota'), q.name, (q.target ? q.target + ' · ' : '') + t('quota.managed_by', { name: q.owner || '–' }),
      h('a', { class: 'btn', href: !manages ? '#/' : q.owner_id === state.me.user.id ? '#/groups' : '#/allgroups' }, t('common.back')),
      manages ? h('button', { class: 'btn danger', type: 'button', onclick: () => {
        if (confirm(t('quota.remove_confirm', { name: q.name }))) act(async () => { await api('DELETE', '/quotas/' + q.id); go('groups'); }, t('quota.removed'));
      } }, t('common.remove')) : null),
    q.uncensored ? h('div', { class: 'notice uncensored' }, h('b', {}, t('quota.unc_title') + ' '), uncensoredInfo().notice,
      q.purpose ? [h('br'), t('unc.purpose_inline', { purpose: q.purpose })] : null) : null,
    h('section', { class: 'card' }, h('h2', {}, t('quota.limits')), h('p', {}, q.describe), q.note ? h('p', { class: 'muted' }, q.note) : null),
    h('section', { class: 'card' }, h('h2', {}, manages ? t('quota.usage_per_person') : t('quota.your_usage')),
      q.usage.length ? pagedTable('quota.usage:' + q.id, q.usage,
        h('tr', {}, h('th', {}, t('col.person')), Object.values(PERIOD).map((p) => h('th', { class: 'num' }, t('quota.col_tokens', { period: p }))), h('th', { class: 'num' }, t('usage.requests_today'))),
        (p) => h('tr', {},
          h('td', { class: 'mono' }, personLabel(p)),
          Object.keys(PERIOD).map((k) => h('td', { class: 'num' }, tokens(tok(p.usage[k])) + (q.tokens[k] != null ? ' / ' + tokens(q.tokens[k]) : ''))),
          h('td', { class: 'num' }, num(p.usage.day.requests) + (q.requests.day != null ? ' / ' + num(q.requests.day) : ''))))
        : h('p', { class: 'empty' }, t('quota.no_usage'))));
}

// ---------- Sparks & Modelle ----------

async function statusPage() {
  const status = await api('GET', '/status');
  const loaded = status.nodes.reduce((a, n) => a + n.models.length, 0);
  const waiting = status.nodes.reduce((a, n) => a + n.models.reduce((b, m) => b + m.waiting, 0), 0);
  const running = status.nodes.reduce((a, n) => a + n.models.reduce((b, m) => b + m.in_flight, 0), 0);
  const issues = status.nodes.reduce((a, n) => a + n.issues.length, 0);
  const outCount = status.nodes.filter((n) => n.out_of_pool).length;
  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.status'), tn('status.nodes', status.nodes.length) + (outCount ? ' (' + t('status.out_count', { n: outCount }) + ')' : '') + ' · ' + tn('public.node_loaded', loaded) + ' · ' + tn('status.requests_waiting', waiting),
      h('button', { class: 'btn', type: 'button', onclick: () => render() }, t('common.refresh'))),
    h('div', { class: 'kpis' },
      h('div', { class: 'kpi' }, h('span', {}, t('status.running')), h('span', { class: 'value' }, num(running))),
      h('div', { class: 'kpi' }, h('span', {}, t('public.queue')), h('span', { class: 'value' + (waiting ? ' accent' : '') }, num(waiting))),
      h('div', { class: 'kpi' }, h('span', {}, t('status.loaded')), h('span', { class: 'value' }, num(loaded))),
      h('div', { class: 'kpi' }, h('span', {}, t('status.issues')), h('span', { class: 'value' + (issues ? ' bad' : '') }, num(issues)))),
    h('div', { class: 'row top' }, status.nodes.map(nodeCard)),
    h('div', { class: 'legend' },
      h('span', {}, h('span', { class: 'swatch ollama' }), 'Ollama'), h('span', {}, h('span', { class: 'swatch llamacpp' }), 'llama.cpp'),
      h('span', {}, h('span', { class: 'swatch vllm' }), 'vLLM'), h('span', {}, h('span', { class: 'swatch free' }), t('status.free'))));
}

function takeOutOfPool(n) {
  openOverlay(t('pool.take_out_title', { name: n.name }), (close) => {
    const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
    const form = h('form', {
      class: 'stack small',
      onsubmit: async (e) => {
        e.preventDefault();
        try {
          await api('POST', '/nodes/' + encodeURIComponent(n.name) + '/pool', { in_pool: false, reason: formData(form).reason });
          close();
          state.flash = { kind: 'ok', text: t('pool.taken_out', { name: n.name }) };
          render();
        } catch (err) {
          error.textContent = err.message;
          error.hidden = false;
        }
      },
    },
    h('p', {}, t('pool.explain')),
    h('div', { class: 'field-group' }, h('label', { for: 'pool-reason' }, t('pool.reason')),
      h('input', { id: 'pool-reason', name: 'reason', class: 'field', placeholder: t('pool.reason_placeholder') })),
    h('span', { class: 'hint' }, t('pool.planned_hint')),
    error,
    h('div', { class: 'actions' },
      h('button', { class: 'btn', type: 'button', onclick: close }, t('common.cancel')),
      h('button', { class: 'btn primary', type: 'submit' }, t('pool.take_out'))));
    return form;
  });
}

/** Speicher je Karte laut Agent: ein Abschnitt je Karte, so breit wie ihr Speicher, gefüllt mit
 *  dem, was dort belegt ist. Welche Modelle auf welcher Karte liegen, entscheiden die Engines. */
function gpuBar(n) {
  const gpus = n.gpus || [];
  if (!gpus.length) return null;
  const label = (g) => t('status.gpu', { index: g.index }) + ' · ' + g.name + ' · ' + mb(g.used_mb) + ' / ' + mb(g.total_mb);
  return h('div', { class: 'stack small' },
    h('span', { class: 'hint' }, t('status.gpus')),
    h('div', { class: 'gpubar', role: 'img', 'aria-label': t('status.gpubar', { name: n.name }) + ' ' + gpus.map(label).join(', ') },
      gpus.map((g) => h('div', { class: 'gpu', style: { flexGrow: String(g.total_mb || 1) }, title: label(g) },
        h('div', { class: 'fill', style: { width: (g.total_mb ? Math.min(100, g.used_mb / g.total_mb * 100) : 0) + '%' } }),
        h('span', {}, label(g))))));
}

function nodeCard(n) {
  const budget = n.budget_mb || 0;
  const models = n.models.slice().sort((a, b) => b.mb - a.mb);
  const state = (m) => {
    if (m.state === 'loading') return h('span', { class: 'muted' }, t('status.loading'));
    if (m.state === 'unloading') return h('span', { class: 'muted' }, t('status.unloading'));
    if (m.in_flight) return h('span', { class: 'status' }, h('span', { class: 'dot accent' }), tn('status.in_flight', m.in_flight));
    return h('span', { class: 'muted' }, t('status.idle', { min: Math.round(m.idle_secs / 60) }));
  };
  const out = n.out_of_pool;
  const draining = out && models.some((m) => m.in_flight);
  return h('section', { class: 'card grow' + (out ? ' out-of-pool' : '') },
    h('div', { class: 'card-head' },
      h('div', { class: 'actions' }, h('h2', { class: 'mono' }, n.name),
        n.budget_mb == null ? h('span', { class: 'chip bad' }, t('status.memory_unknown')) : h('span', { class: 'chip good' }, t('status.reachable')),
        out ? h('span', { class: 'chip bad' }, out.manual ? t('pool.not_in_pool') : t('kind.maintenance')) : h('span', { class: 'chip' }, t('pool.in_pool'))),
      h('span', { class: 'mono muted' }, mb(n.used_mb) + ' / ' + mb(n.budget_mb))),
    out ? h('div', { class: 'notice warn' },
      h('b', {}, out.manual ? t('pool.taken_out_head') : t('pool.maintenance_head')),
      out.manual ? ' ' + t('pool.by_on', { name: out.by, date: when(out.since) }) : out.until ? ' ' + t('pool.until', { date: when(out.until) }) : '',
      ': ' + out.reason + '. ',
      draining ? t('pool.draining') : t('pool.idle'))
      : null,
    n.suspended_pins.length ? h('div', { class: 'notice' }, t('pool.suspended_pins') + ' ', h('span', { class: 'mono' }, n.suspended_pins.join(', '))) : null,
    h('div', { class: 'actions' },
      !out ? h('button', { class: 'btn small', type: 'button', onclick: () => takeOutOfPool(n) }, t('pool.take_out')) : null,
      out && out.manual ? h('button', { class: 'btn small primary', type: 'button', onclick: () => act(() => api('POST', '/nodes/' + encodeURIComponent(n.name) + '/pool', { in_pool: true }), t('pool.back_in', { name: n.name })) }, t('pool.put_back')) : null,
      out && !out.manual ? h('a', { class: 'btn small', href: '#/schedule' }, t('pool.to_schedule')) : null),
    h('div', { class: 'membar', role: 'img', 'aria-label': t('status.membar', { name: n.name }) + ' ' + models.map((m) => m.model + ' ' + mb(m.mb)).join(', ') },
      models.map((m) => h('div', { class: m.engine + (m.state === 'loaded' ? '' : ' loading'), style: { width: (budget ? m.mb / budget * 100 : 0) + '%' }, title: m.model + ' · ' + mb(m.mb) }, m.model))),
    gpuBar(n),
    n.issues.map((i) => h('div', { class: 'notice warn' }, i)),
    models.length ? h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('col.model')), h('th', {}, t('col.engine')), h('th', { class: 'num' }, t('public.memory')), h('th', {}, t('col.status')), h('th', { class: 'num' }, t('status.waiting')))),
      h('tbody', {}, models.map((m) => h('tr', {},
        h('td', { class: 'mono' }, m.model, uncTag(uncensoredModel(m.engine + '/' + m.model))), h('td', {}, h('span', { class: 'chip ' + m.engine }, ENGINE[m.engine] || m.engine)),
        h('td', { class: 'num' }, mb(m.mb)), h('td', {}, m.pinned ? h('span', { class: 'chip accent' }, t('status.pinned')) : null, ' ', state(m)),
        h('td', { class: 'num' }, m.waiting || '–'))))))
      : h('p', { class: 'empty' }, t('status.none_loaded')),
    n.events.length ? h('details', {}, h('summary', {}, t('status.events', { n: n.events.length })),
      h('ol', { class: 'events' }, n.events.map((e) => h('li', {}, h('span', { class: 'mono' }, clock(e.ts)), h('span', {}, e.message))))) : null,
    h('details', {}, h('summary', {}, t('status.settings')),
      (n.engines || []).map((e) => h('pre', { class: 'settings' }, ENGINE[e.engine] + '\n' + e.settings.join('\n')))));
}

// ---------- Uncensored ----------

/** Modelle als uncensored markieren und Lecturern erlauben, uncensored Kontingente und eigene
 *  uncensored Keys anzulegen (Administratoren) */
async function uncensoredPage() {
  const [data, models] = await Promise.all([api('GET', '/uncensored'), api('GET', '/models')]);
  // Für die Labels auf den anderen Seiten
  if (state.me.uncensored) state.me.uncensored.models = data.models;
  // Markierte Modelle, die gerade kein Rechner anbietet, bleiben zum Aufheben in der Liste
  const all = models.map((m) => ({ id: m.id, engine: m.engine, model: m.model, nodes: m.nodes }));
  for (const id of data.models) {
    if (!all.some((m) => m.id === id)) {
      const [engine, ...rest] = id.split('/');
      all.push({ id, engine, model: rest.join('/'), nodes: [] });
    }
  }
  all.sort((a, b) => a.engine.localeCompare(b.engine) || a.model.localeCompare(b.model));
  const toggle = (label, checked, onchange) => h('input', { type: 'checkbox', checked, 'aria-label': label, onchange });
  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.uncensored'), t('unc.page_sub')),
    h('div', { class: 'notice uncensored' }, uncensoredInfo().notice,
      ' ' + t('unc.page_notice')),
    h('section', { class: 'card' }, h('h2', {}, t('quota.models')),
      all.length ? h('div', { class: 'table-wrap' }, h('table', {},
        h('thead', {}, h('tr', {}, h('th', {}, t('col.model')), h('th', {}, t('col.engine')), h('th', {}, t('col.node')), h('th', {}, t('page.uncensored')))),
        h('tbody', {}, all.map((m) => {
          const marked = data.models.includes(m.id);
          return h('tr', {},
            h('td', { class: 'mono' }, m.model, uncTag(marked)),
            h('td', {}, h('span', { class: 'chip ' + m.engine }, ENGINE[m.engine] || m.engine)),
            h('td', { class: 'mono muted' }, m.nodes.length ? m.nodes.join(', ') : t('unc.not_offered')),
            h('td', {}, toggle(m.id + ' uncensored', marked, (e) => act(() => api('PUT', '/uncensored/models', { model: m.id, uncensored: e.target.checked }),
              t(e.target.checked ? 'unc.model_on' : 'unc.model_off', { name: m.model })))));
        }))))
        : h('p', { class: 'empty' }, t('unc.no_models')),
      h('span', { class: 'hint' }, t('unc.mark_hint'))),
    h('section', { class: 'card' }, h('h2', {}, t('role.lecturer')),
      data.lecturers.length ? pagedTable('uncensored.lecturers', data.lecturers,
        h('tr', {}, h('th', {}, t('role.lecturer')), h('th', {}, t('unc.may_grant'))),
        (l) => h('tr', {},
          h('td', { class: 'mono' }, l.username, uncTag(l.uncensored)),
          h('td', {}, toggle(t('unc.may_grant_label', { name: l.username }), l.uncensored, (e) => {
            if (!e.target.checked && !confirm(t('unc.revoke_confirm', { name: l.username }))) {
              e.target.checked = true;
              return;
            }
            act(() => api('PUT', '/uncensored/lecturers/' + encodeURIComponent(l.username), { uncensored: e.target.checked }),
              t(e.target.checked ? 'unc.granted' : 'unc.revoked', { name: l.username }));
          }))))
        : h('p', { class: 'empty' }, t('unc.no_lecturers')),
      h('span', { class: 'hint' }, t('unc.revoke_hint'))));
}

// ---------- Modellkatalog ----------

/** Was jedes Modell versteht und erzeugt und wofür es da ist; die Engines schlagen vor, der
 *  Administrator legt fest. Alle sehen es unter „Endpunkte“ auf der Seite API-Keys. */
async function catalogPage() {
  const models = await api('GET', '/catalog');
  const search = h('input', { type: 'search', class: 'field', placeholder: t('catalog.search_placeholder'), 'aria-label': t('catalog.search'), value: state.catalogSearch || '' });
  const engines = ['all', ...['ollama', 'llamacpp', 'vllm'].filter((e) => models.some((m) => m.engine === e))];
  if (!engines.includes(state.catalogEngine)) state.catalogEngine = 'all';
  const engineFilter = engines.length > 2 ? segmented('catalog-engine', engines.map((e) => [e, e === 'all' ? t('catalog.all') : ENGINE[e]]), state.catalogEngine,
    (v) => { state.catalogEngine = v; update(true); }) : null;
  const count = h('span', { class: 'muted' });
  const rows = h('tbody', {});
  const pages = pager('catalog', (part) => rows.replaceChildren(...part.map(row)));
  const unknown = models.filter((m) => !m.input.length).length;
  const SOURCE = { auto: ['good', t('catalog.src_auto'), t('catalog.src_auto_tip')], manual: ['accent', t('catalog.src_manual'), t('catalog.src_manual_tip')], unknown: ['', t('catalog.src_unknown'), t('catalog.src_unknown_tip')] };
  const source = (m) => (m.manual ? 'manual' : m.input.length ? 'auto' : 'unknown');
  const sourceChip = (m) => { const [cls, label, tip] = SOURCE[source(m)]; return h('span', { class: 'chip ' + cls, title: tip }, label); };
  const grid = (list, all, label) => h('span', { class: 'mods' }, h('span', { class: 'sr-only' }, label + ': ' + (list.length ? list.map(modName).join(', ') : t('mod.unknown'))),
    all.map((x) => modIcon(x, list.includes(x))));

  const page = h('div', { class: 'stack' },
    head(t('section.admin'), t('page.catalog'), t('catalog.sub'),
      h('button', { class: 'btn', type: 'button', onclick: (e) => {
        e.currentTarget.disabled = true;
        act(() => api('POST', '/catalog/detect'), (r) => tn('catalog.detected', r.detected));
      } }, icon('refresh'), t('catalog.detect'))),
    unknown ? h('div', { class: 'notice warn', role: 'status' }, icon('uncensored'), tn('catalog.unknown_notice', unknown)) : null,
    h('section', { class: 'card' },
      h('div', { class: 'toolbar' }, search, engineFilter, count),
      models.length ? [h('div', { class: 'table-wrap' }, h('table', { class: 'catalog' },
        h('thead', {}, h('tr', {}, h('th', {}, t('col.model')), h('th', {}, t('catalog.input')), h('th', {}, t('catalog.output')),
          h('th', {}, t('catalog.purpose')), h('th', {}, t('catalog.source')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
        rows)), pages.nav,
      h('div', { class: 'legend' },
        h('span', {}, h('span', { class: 'mod' }), t('catalog.legend_on')), h('span', {}, h('span', { class: 'mod off' }), t('catalog.legend_off')),
        ...Object.keys(SOURCE).map((k) => h('span', {}, h('span', { class: 'chip ' + SOURCE[k][0] }, SOURCE[k][1]), SOURCE[k][2])))]
        : h('p', { class: 'empty' }, t('models.none'))));

  search.addEventListener('input', () => update(true));
  update(false);
  return page;

  function update(fromStart) {
    state.catalogSearch = search.value;
    const q = search.value.trim().toLowerCase();
    const shown = models.filter((m) => (state.catalogEngine === 'all' || m.engine === state.catalogEngine)
      && (!q || [m.id, ...Object.values(m.purposes)].some((v) => v.toLowerCase().includes(q))));
    count.textContent = t('common.of', { a: num(shown.length), b: num(models.length) });
    pages.set(shown, fromStart);
  }

  function row(m) {
    return h('tr', {},
      h('td', {}, h('span', { class: 'chip ' + m.engine }, ENGINE[m.engine]), ' ', h('span', { class: 'mono' }, m.model, uncTag(m.uncensored))),
      h('td', {}, grid(m.input, INPUTS, t('catalog.input'))),
      h('td', {}, grid(m.output, OUTPUTS, t('catalog.output'))),
      h('td', { class: 'wrap' }, m.purpose ? m.purpose : h('span', { class: 'muted' }, t('catalog.no_purpose'))),
      h('td', {}, sourceChip(m)),
      h('td', {}, h('div', { class: 'actions' }, h('button', { class: 'btn small', type: 'button', onclick: () => editModel(m) }, t('catalog.edit')))));
  }

  /** Bearbeiten eines Modells im Overlay: Ein- und Ausgabe, Einsatzzweck je Sprache */
  function editModel(m) {
    const det = m.detected;
    const toggles = (all, current, detected) => h('div', { class: 'toggles' }, all.map((x) => {
      const b = h('button', { type: 'button', class: 'tog', 'data-mod': x, 'aria-pressed': String(current.includes(x)),
        onclick: () => b.setAttribute('aria-pressed', b.getAttribute('aria-pressed') === 'true' ? 'false' : 'true') },
      icon('m.' + x), modName(x),
      detected.includes(x) ? [h('span', { class: 'det', title: t('catalog.detected_mark') }), h('span', { class: 'sr-only' }, ' (' + t('catalog.detected_mark') + ')')] : null);
      return b;
    }));
    const inputs = toggles(INPUTS, m.input, det ? det.input : []);
    const outputs = toggles(OUTPUTS, m.output, det ? det.output : []);
    const picked = (box) => [...box.querySelectorAll('[aria-pressed=true]')].map((b) => b.dataset.mod);
    // Ein Feld je Sprache, die der Proxy kennt; die Sprache der Installation zuerst, ihr Text
    // gilt auch dort, wo eine Übersetzung fehlt
    const install = state.me.install_language;
    const langs = (state.me.languages || [{ code: install, name: install }]).slice()
      .sort((a, b) => (b.code === install) - (a.code === install));
    const purposes = langs.map((l) => {
      const input = h('input', { id: 'catalog-purpose-' + l.code, class: 'field', maxlength: 120, lang: l.code,
        value: m.purposes[l.code] || '', placeholder: l.code === I18N.lang ? t('catalog.purpose_placeholder') : '' });
      const counter = h('span', { class: 'hint mono' });
      const countChars = () => { counter.textContent = input.value.length + ' / 120'; };
      input.addEventListener('input', countChars);
      countChars();
      return { code: l.code, input, el: h('div', { class: 'field-group' },
        h('label', { for: input.id }, t('catalog.purpose_in', { language: l.name })), input,
        h('div', { class: 'hint-row' }, h('span', { class: 'hint' }, l.code === install ? t('catalog.purpose_install') : ''), counter)) };
    });
    const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
    const how = det ? t('catalog.via_' + det.via, { raw: det.raw, when: when(det.at) }) : t('catalog.not_detected_' + m.engine);
    let close;
    const save = async (input, output) => {
      try {
        await api('PUT', '/catalog', { model: m.id, input, output, purposes: Object.fromEntries(purposes.map((p) => [p.code, p.input.value])) });
        close();
        state.flash = { kind: 'ok', text: t('catalog.saved', { name: m.model }) };
        await render();
      } catch (e) {
        error.textContent = e.message;
        error.hidden = false;
      }
    };
    close = openOverlay([t('catalog.edit_title'), ' ', h('span', { class: 'mono' }, m.id)], (done) => h('div', { class: 'stack small' },
      h('div', { class: 'catalog-edit-head' }, sourceChip(m), h('span', { class: 'hint det-legend' }, h('span', { class: 'det' }), t('catalog.detected_mark'))),
      h('div', { class: 'notice' }, icon('info'), h('span', {}, how)),
      h('div', { class: 'edit-grid' },
        h('fieldset', {}, h('legend', {}, t('catalog.input_legend')), inputs),
        h('fieldset', {}, h('legend', {}, t('catalog.output_legend')), outputs)),
      purposes.map((p) => p.el),
      h('span', { class: 'hint' }, t('catalog.purpose_hint')),
      error,
      h('div', { class: 'actions' },
        h('button', { class: 'btn primary', type: 'button', onclick: () => {
          const input = picked(inputs), output = picked(outputs);
          // Ohne Erkennung und ohne Auswahl bleibt es beim Zweck
          if (!det && !input.length && !output.length) save(null, null);
          else save(input, output);
        } }, t('catalog.save')),
        h('button', { class: 'btn', type: 'button', disabled: !det || !m.manual, onclick: () => save(null, null) }, t('catalog.reset')),
        h('button', { class: 'btn', type: 'button', onclick: done }, t('common.cancel')))));
    // Zwei Spalten für Ein- und Ausgabe brauchen mehr Platz als ein gewöhnlicher Dialog
    const dialogs = document.querySelectorAll('.dialog');
    dialogs[dialogs.length - 1].classList.add('wide');
  }
}

// ---------- Zeitplan ----------

/** Verteilt sich überschneidende Abschnitte eines Tages auf Spuren nebeneinander. Abschnitte, die
 * sich direkt oder über andere überschneiden, bilden eine Gruppe und teilen sich die Breite. */
function layoutLanes(segments) {
  const sorted = segments.slice().sort((a, b) => a.from - b.from || b.to - a.to);
  const result = [];
  let group = [];
  let laneEnds = [];
  let groupEnd = 0;
  const close = () => { for (const s of group) s.lanes = laneEnds.length; group = []; laneEnds = []; };
  for (const seg of sorted) {
    if (group.length && seg.from >= groupEnd) close();
    let lane = laneEnds.findIndex((end) => end <= seg.from);
    if (lane < 0) { lane = laneEnds.length; laneEnds.push(0); }
    laneEnds[lane] = seg.to;
    const placed = { ...seg, lane };
    group.push(placed);
    result.push(placed);
    groupEnd = group.length === 1 ? seg.to : Math.max(groupEnd, seg.to);
  }
  close();
  return result;
}

const KIND_LABEL = labels('kind', ['pin', 'exclusive', 'window', 'maintenance']);
/** Ob ein Eintrag ein uncensored Modell betrifft */
const entryUncensored = (e) => (e.kind.kind === 'pin' ? uncensoredModel(e.kind.engine + '/' + e.kind.model)
  : e.kind.kind === 'window' ? e.kind.models.some(uncensoredModel) : false);

function startOfWeek(offset) {
  const now = new Date();
  const monday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - ((now.getDay() + 6) % 7) + offset * 7);
  return monday;
}

function isoWeek(date) {
  const d = new Date(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()));
  d.setUTCDate(d.getUTCDate() + 4 - (d.getUTCDay() || 7));
  const yearStart = new Date(Date.UTC(d.getUTCFullYear(), 0, 1));
  return Math.ceil(((d - yearStart) / 86400000 + 1) / 7);
}

const hhmm = (d) => String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');

function atTime(day, time) {
  const [hh, mm] = time.split(':').map(Number);
  return new Date(day.getFullYear(), day.getMonth(), day.getDate(), hh, mm);
}

/** Abschnitte eines Eintrags an einem Tag, als [Beginn, Ende], beschnitten auf den Tag und die Gültigkeit */
function occurrences(e, dayStart) {
  const dayEnd = new Date(dayStart.getTime() + 86400000);
  const from = e.time.from ? new Date(e.time.from * 1000) : null;
  const until = e.time.until ? new Date(e.time.until * 1000) : null;
  const clip = ([a, b]) => {
    const s2 = new Date(Math.max(a, dayStart, from || a));
    const e2 = new Date(Math.min(b, dayEnd, until || b));
    return e2 > s2 ? [[s2, e2]] : [];
  };
  const w = e.time.weekly;
  if (!w) return clip([dayStart, dayEnd]);
  const code = (d) => WEEKDAYS[(d.getDay() + 6) % 7][2];
  // Alle n Wochen: zählt die Woche, in der ein Abschnitt beginnt, ab der Woche des Beginns
  const monday = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate() - ((d.getDay() + 6) % 7));
  const inRhythm = (day) => w.every <= 1 || !from
    || Math.round((monday(day) - monday(from)) / (7 * 86400000)) % w.every === 0;
  const result = [];
  const start = w.start.slice(0, 5);
  const end = w.end.slice(0, 5);
  if (w.days.includes(code(dayStart)) && inRhythm(dayStart)) {
    const a = atTime(dayStart, start);
    const b = end > start ? atTime(dayStart, end) : dayEnd;
    result.push(...clip([a, b]));
  }
  // Über Mitternacht: der Rest vom Vortag
  const prev = new Date(dayStart.getTime() - 86400000);
  if (end < start && w.days.includes(code(prev)) && inRhythm(prev)) result.push(...clip([dayStart, atTime(dayStart, end)]));
  return result;
}

/** Einträge ohne Uhrzeit und ohne Rhythmus: sie gelten dauerhaft und stehen nicht im Raster */
const permanentEntries = (entries) => entries.filter((e) => !e.time.from && !e.time.until && !e.time.weekly);

/** Kalender: eine Spalte je Tag, eine Zeile je Stunde, eine Linie bei der aktuellen Uhrzeit.
 *  Mit `pick(Tag, Minuten, Minuten)` lässt sich ein Zeitraum aufziehen, um einen Eintrag anzulegen;
 *  ohne ist der Plan nur zum Lesen. `open(e)` öffnet die Einzelansicht, `byline(e)` nennt den
 *  Ersteller, was nur in der Verwaltung sinnvoll ist. */
function weekCalendar(entries, weekStart, { pick, open, byline } = {}) {
  const HOUR = 22;
  const SLOT = 30;
  const timed = entries.filter((e) => e.time.from || e.time.until || e.time.weekly);
  const grid = h('div', { class: 'cal' + (pick ? '' : ' readonly') });
  grid.append(h('div', { class: 'cal-corner' }));
  for (let d = 0; d < 7; d++) {
    const day = new Date(weekStart.getTime() + d * 86400000);
    const today = day.toDateString() === new Date().toDateString();
    grid.append(h('div', { class: 'cal-day' + (today ? ' today' : '') }, WEEKDAYS[d][1], ' ', h('span', { class: 'mono' }, dayOfMonth(day))));
  }
  const hours = h('div', { class: 'cal-hours mono', style: { height: (24 * HOUR) + 'px' } });
  for (let hr = 0; hr < 24; hr += 2) hours.append(h('span', { style: { top: (hr * HOUR) + 'px' } }, String(hr).padStart(2, '0')));
  grid.append(hours);
  for (let d = 0; d < 7; d++) {
    const dayStart = new Date(weekStart.getTime() + d * 86400000);
    const col = h('div', { class: 'cal-col', style: { height: (24 * HOUR) + 'px' },
      title: pick ? t('cal.drag_hint') : null });
    const segments = timed.flatMap((e) => occurrences(e, dayStart).map(([from, to]) => ({ e, from, to })));
    for (const { e, from, to, lane, lanes } of layoutLanes(segments)) {
      const top = (from - dayStart) / 3600000 * HOUR;
      const height = Math.max(16, (to - from) / 3600000 * HOUR);
      const who = byline ? ' · ' + t('overview.quota_by', { name: byline(e) }) : '';
      col.append(h('button', { type: 'button', class: 'ev ' + e.kind.kind,
        style: { top: top + 'px', height: height + 'px', left: 'calc(' + (lane * 100 / lanes) + '% + 2px)', width: 'calc(' + (100 / lanes) + '% - 4px)' },
        title: e.subject + ' · ' + e.describe + who, onpointerdown: (ev) => ev.stopPropagation(), onclick: () => open && open(e) },
      h('span', { class: 'ev-kind' }, KIND_LABEL[e.kind.kind], uncTag(entryUncensored(e))), h('span', { class: 'mono' }, e.subject),
      e.note ? h('span', {}, e.note) : null, byline ? h('span', { class: 'ev-by' }, t('overview.quota_by', { name: byline(e) })) : null,
      h('span', { class: 'mono' }, hhmm(from) + '–' + (to.getTime() === dayStart.getTime() + 86400000 ? '24:00' : hhmm(to)))));
    }
    // Linie für die aktuelle Uhrzeit im heutigen Tag, hält sich alle 30 Sekunden aktuell
    if (dayStart.toDateString() === new Date().toDateString()) {
      const line = h('div', { class: 'cal-now' }, h('span', {}));
      const place = () => {
        const now = new Date();
        line.style.top = ((now.getHours() * 60 + now.getMinutes()) / 60 * HOUR) + 'px';
        line.firstChild.textContent = hhmm(now);
      };
      place();
      const tick = setInterval(() => {
        if (!col.isConnected) return clearInterval(tick);
        place();
      }, 30000);
      col.append(line);
    }
    if (pick) {
      // Minuten seit Tagesbeginn an der Zeigerposition, auf halbe Stunden gerastert
      const minutes = (ev, round) => {
        const y = ev.clientY - col.getBoundingClientRect().top;
        return Math.min(24 * 60, Math.max(0, round(y / HOUR * 60 / SLOT) * SLOT));
      };
      let drag = null;
      const sel = h('div', { class: 'cal-sel', hidden: true });
      col.append(sel);
      const show = () => {
        const [a, b] = [Math.min(drag.start, drag.end), Math.max(drag.start, drag.end)];
        Object.assign(sel.style, { top: (a / 60 * HOUR) + 'px', height: ((b - a) / 60 * HOUR) + 'px' });
        sel.textContent = mm(a) + '–' + mm(b);
        sel.hidden = false;
      };
      col.addEventListener('pointerdown', (ev) => {
        if (ev.button !== 0) return;
        ev.preventDefault();
        if (col.setPointerCapture && ev.pointerId !== undefined) col.setPointerCapture(ev.pointerId);
        const start = minutes(ev, Math.floor);
        drag = { start, end: Math.min(24 * 60, start + 60) };
        show();
      });
      col.addEventListener('pointermove', (ev) => {
        if (!drag) return;
        const m = minutes(ev, Math.ceil);
        // Nach oben gezogen: der Beginn rastet nach unten ab
        drag.end = m > drag.start ? m : Math.max(0, minutes(ev, Math.floor));
        if (drag.end === drag.start) drag.end = drag.start + SLOT;
        show();
      });
      col.addEventListener('pointerup', () => {
        if (!drag) return;
        const [a, b] = [Math.min(drag.start, drag.end), Math.max(drag.start, drag.end)];
        drag = null;
        pick(dayStart, a, b);
        sel.hidden = true;
      });
      col.addEventListener('pointercancel', () => { drag = null; sel.hidden = true; });
    }
    grid.append(col);
  }
  return grid;
}

/** Leiste über dem Kalender: die dauerhaften Einträge und die Farben der vier Arten */
function calendarToolbar(permanent, open) {
  return h('div', { class: 'toolbar' },
    h('span', { class: 'muted' }, t('cal.permanent')),
    permanent.length ? permanent.map((e) => h('button', { type: 'button', class: 'chip ' + (e.kind.kind === 'pin' ? 'accent' : '') + ' mono', onclick: () => open(e) }, KIND_LABEL[e.kind.kind] + ' · ' + e.subject, uncTag(entryUncensored(e)))) : h('span', { class: 'muted' }, '–'),
    h('span', { class: 'legend' }, ['pin', 'exclusive', 'window', 'maintenance'].map((k) => h('span', {}, h('span', { class: 'swatch ev-' + k }), KIND_LABEL[k]))));
}

async function schedulePage() {
  const [entries, models, groups, status] = await Promise.all([api('GET', '/schedule'), api('GET', '/models'), api('GET', '/groups'), api('GET', '/status')]);
  const nodes = status.nodes.map((n) => n.name);
  const weekStart = startOfWeek(state.week || 0);
  const weekEnd = new Date(weekStart.getTime() + 7 * 86400000);
  const label = t('cal.week', { n: isoWeek(weekStart) }) + ' · ' + weekStart.toLocaleDateString(loc(), { day: '2-digit', month: '2-digit' }) + '–'
    + new Date(weekEnd.getTime() - 1).toLocaleDateString(loc(), { day: '2-digit', month: '2-digit', year: 'numeric' });
  const permanent = permanentEntries(entries);
  const shiftWeek = (d) => { state.week = d === 0 ? 0 : (state.week || 0) + d; render(); };
  const newEntry = (preset) => openOverlay(t('sched.new'), (close) => scheduleForm(models, groups, nodes, preset, close));
  const editEntry = (e) => openOverlay(t('sched.edit_title'), (close) => scheduleForm(models, groups, nodes, null, close, e));
  const creator = (e) => e.creator || (e.created_by ? '#' + e.created_by : t('actor.cli'));

  function showEntry(e) {
    openOverlay(KIND_LABEL[e.kind.kind] + ': ' + e.subject, (close) => h('div', { class: 'stack small' },
      h('dl', { class: 'facts' },
        h('dt', {}, t('cal.when')), h('dd', {}, e.describe),
        h('dt', {}, t('cal.state')), h('dd', {}, e.active ? t('cal.active') : t('cal.inactive')),
        h('dt', {}, t('sched.created_by')), h('dd', { class: 'mono' }, creator(e)),
        e.note ? [h('dt', {}, t('cal.note')), h('dd', {}, e.note)] : null),
      h('div', { class: 'actions' },
        h('button', { class: 'btn', type: 'button', onclick: close }, t('common.close')),
        e.editable ? h('button', { class: 'btn', type: 'button', onclick: () => editEntry(e) }, t('common.edit')) : null,
        h('button', { class: 'btn danger', type: 'button', onclick: () => { close(); act(() => api('DELETE', '/schedule/' + e.id), t('sched.removed')); } }, t('common.remove')))));
  }

  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.schedule'), t('sched.sub'),
      h('button', { class: 'btn icon', type: 'button', 'aria-label': t('cal.prev_week'), onclick: () => shiftWeek(-1) }, '‹'),
      h('span', { class: 'mono' }, label),
      h('button', { class: 'btn icon', type: 'button', 'aria-label': t('cal.next_week'), onclick: () => shiftWeek(1) }, '›'),
      h('button', { class: 'btn', type: 'button', onclick: () => shiftWeek(0) }, t('cal.today')),
      h('button', { class: 'btn primary', type: 'button', onclick: () => newEntry(null) }, t('sched.new'))),
    calendarToolbar(permanent, showEntry),
    h('section', { class: 'card cal-card' },
      weekCalendar(entries, weekStart, { pick: (day, start, end) => newEntry({ day, start, end }), open: showEntry, byline: creator })),
    h('section', { class: 'card' }, h('h2', {}, t('sched.all')),
      entries.length ? pagedTable('schedule', entries,
        h('tr', {}, h('th', {}, t('quota.kind')), h('th', {}, t('sched.what')), h('th', {}, t('cal.when')), h('th', {}, t('cal.state')), h('th', {}, t('cal.note')), h('th', {}, t('col.by')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions')))),
        (e) => h('tr', {},
          h('td', {}, h('span', { class: 'chip' + (e.kind.kind === 'pin' ? ' accent' : '') }, KIND_LABEL[e.kind.kind] || e.kind.kind)),
          h('td', { class: 'mono wrap' }, e.subject, uncTag(entryUncensored(e))), h('td', { class: 'wrap' }, e.describe),
          h('td', {}, e.active ? h('span', { class: 'status' }, h('span', { class: 'dot good' }), t('key.active')) : h('span', { class: 'muted' }, t('sched.inactive'))),
          h('td', { class: 'wrap' }, e.note), h('td', { class: 'mono' }, creator(e)),
          h('td', {}, h('div', { class: 'actions' },
            e.editable ? h('button', { class: 'btn small', type: 'button', onclick: () => editEntry(e) }, t('common.edit')) : null,
            h('button', { class: 'btn small danger', type: 'button', onclick: () => act(() => api('DELETE', '/schedule/' + e.id), t('sched.removed')) }, t('common.remove'))))))
        : h('p', { class: 'empty' }, t('sched.empty'))));
}

const mm = (m) => String(Math.floor(m / 60)).padStart(2, '0') + ':' + String(m % 60).padStart(2, '0');

/** Datum und Minuten seit Tagesbeginn als Wert für ein datetime-local-Feld */
function localValue(day, minutes) {
  const d = new Date(day.getFullYear(), day.getMonth(), day.getDate(), 0, minutes);
  const p = (n) => String(n).padStart(2, '0');
  return d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()) + 'T' + p(d.getHours()) + ':' + p(d.getMinutes());
}

const dateOf = (v) => v.slice(0, 10);
const timeOf = (v) => v.slice(11, 16);
const fromUnix = (ts) => { const d = new Date(ts * 1000); return localValue(d, d.getHours() * 60 + d.getMinutes()); };

/** Beginn und Ende eines bestehenden Eintrags für das Formular: bei wöchentlichen der erste Termin */
function entryTimes(e) {
  const w = e.time.weekly;
  if (!w) return { from: e.time.from ? fromUnix(e.time.from) : '', until: e.time.until ? fromUnix(e.time.until) : '' };
  const first = e.time.from ? new Date(e.time.from * 1000) : new Date();
  const [sh, sm] = w.start.split(':').map(Number);
  const [eh, em] = w.end.split(':').map(Number);
  const start = sh * 60 + sm;
  let end = eh * 60 + em;
  if (end <= start) end += 24 * 60; // über Mitternacht oder ganztags
  const repeatUntil = e.time.until ? dateOf(localValue(new Date((e.time.until - 86400) * 1000), 0)) : '';
  return { from: localValue(first, start), until: localValue(first, end), repeatUntil };
}

/** Formular für einen Zeitplaneintrag: neu (mit dem im Kalender markierten Zeitraum) oder ein eigener zum Bearbeiten */
function scheduleForm(models, groups, nodes, preset, close, entry) {
  const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
  const fail = (text) => { error.textContent = text; error.hidden = false; };
  const k = entry ? entry.kind : null;
  const times = entry ? entryTimes(entry) : {
    from: preset ? localValue(preset.day, preset.start) : '',
    until: preset ? localValue(preset.day, preset.end) : '',
    repeatUntil: '',
  };
  const w = entry && entry.time.weekly;
  const weekdayOf = (v) => (v ? WEEKDAYS[(new Date(dateOf(v) + 'T00:00').getDay() + 6) % 7][0] : null);
  // Wöchentlich heißt: am Wochentag des Beginns. Ältere Einträge von der Kommandozeile können
  // mehrere Tage haben; die bleiben beim Bearbeiten erhalten.
  const legacyDays = w && w.days.length > 1 ? WEEKDAYS.filter(([, , en]) => w.days.includes(en)).map(([code]) => code) : null;

  const fromInput = h('input', { id: 's-from', name: 'from', type: 'datetime-local', class: 'field mono', required: true, value: times.from });
  const untilInput = h('input', { id: 's-until', name: 'until', type: 'datetime-local', class: 'field mono', required: true, value: times.until });
  const repeat = h('select', { id: 's-repeat', name: 'repeat', class: 'field', onchange: () => showRepeat() },
    h('option', { value: 'none', selected: !w }, t('sched.repeat_none')), h('option', { value: 'weekly', selected: !!w }, t('sched.repeat_weekly')));
  const every = h('select', { id: 's-every', name: 'every', class: 'field' },
    [1, 2, 3, 4].map((n) => h('option', { value: n, selected: (w ? w.every : 1) === n }, t('sched.every_' + n))));
  const weekly = h('div', { class: 'stack small' },
    h('div', { class: 'fields' },
      h('div', { class: 'field-group' }, h('label', { for: 's-every' }, t('sched.rhythm')), every),
      h('div', { class: 'field-group' }, h('label', { for: 's-repeat-until' }, t('sched.repeat_until')),
        h('input', { id: 's-repeat-until', name: 'repeat_until', type: 'date', class: 'field mono', value: times.repeatUntil || '' }))),
    h('span', { class: 'hint' }, t('sched.weekly_hint')),
    legacyDays ? h('span', { class: 'hint' }, t('sched.legacy_days', { days: legacyDays.map((c) => t('weekday.' + c)).join(', ') })) : null);
  function showRepeat() { weekly.hidden = repeat.value !== 'weekly'; }
  // Beim Ändern des Beginns das Ende mitziehen
  let lastFrom = fromInput.value;
  fromInput.addEventListener('change', () => {
    const a = new Date(lastFrom);
    const b = new Date(fromInput.value);
    const u = new Date(untilInput.value);
    if (lastFrom && untilInput.value && !isNaN(b)) {
      const moved = new Date(u.getTime() + (b - a));
      untilInput.value = localValue(moved, moved.getHours() * 60 + moved.getMinutes());
    }
    lastFrom = fromInput.value;
  });

  // Gegenstand: Modell (Pin), Gruppen und Personen (Exklusiv), Modelle (Zeitfenster)
  const subject = h('div', { class: 'stack small' });
  let kind = k ? k.kind : 'pin';
  function showSubject() {
    if (kind === 'pin') {
      const nodeBox = h('div', { class: 'field-group', hidden: true });
      const picker = modelPicker(models, 's-model', false);
      const showNodes = () => {
        const m = models.find((x) => x.id === checkedValues(picker, 's-model')[0]);
        nodeBox.hidden = !m || m.nodes.length < 2;
        if (!m) return;
        const chosen = k && k.kind === 'pin' && m.id === k.engine + '/' + k.model ? k.node : m.nodes[0];
        nodeBox.replaceChildren(h('label', { for: 's-node' }, t('sched.on_node')),
          h('select', { id: 's-node', name: 'node', class: 'field mono' }, m.nodes.map((n) => h('option', { value: n, selected: n === chosen }, n))));
      };
      picker.addEventListener('change', showNodes);
      if (k && k.kind === 'pin') {
        for (const i of picker.querySelectorAll('input')) i.checked = i.value === k.engine + '/' + k.model;
      }
      showNodes();
      subject.replaceChildren(h('span', { class: 'label' }, t('col.model')), picker, nodeBox);
    }
    if (kind === 'exclusive') {
      const names = (entry && entry.names) || { users: [], groups: [] };
      const users = h('input', { id: 's-users', name: 'users', class: 'field mono', placeholder: 'anna, mueller', value: names.users.join(', ') });
      subject.replaceChildren(h('span', { class: 'label' }, t('col.groups')),
        groups.length ? h('div', { class: 'model-picker' }, groups.map((g) => h('label', { class: 'check' },
          h('input', { type: 'checkbox', name: 's-group', value: g.name, checked: names.groups.includes(g.name) }),
          h('span', { class: 'mono' }, g.name), h('span', { class: 'hint' }, g.owner || ''))))
          : h('p', { class: 'empty' }, t('sched.no_groups')),
        h('div', { class: 'field-group' }, h('label', { for: 's-users' }, t('sched.people')), users),
        directoryAdder('s-users-search', users, ', '));
    }
    if (kind === 'maintenance') {
      subject.replaceChildren(h('span', { class: 'label' }, t('col.node')),
        h('div', { class: 'model-picker' }, nodes.map((n) => h('label', { class: 'check' },
          h('input', { type: 'radio', name: 's-maint-node', value: n, checked: k && k.kind === 'maintenance' && k.node === n }),
          h('span', { class: 'mono' }, n)))),
        h('span', { class: 'hint' }, t('sched.maintenance_hint')));
    }
    if (kind === 'window') {
      const picker = modelPicker(models, 's-model', true);
      if (k && k.kind === 'window') for (const i of picker.querySelectorAll('input')) i.checked = k.models.includes(i.value);
      subject.replaceChildren(h('span', { class: 'label' }, t('sched.only_models')), picker);
    }
  }
  showSubject();
  showRepeat();

  const form = h('form', {
    class: 'stack small',
    onsubmit: async (ev) => {
      ev.preventDefault();
      error.hidden = true;
      const d = formData(form);
      const body = { kind, note: d.note };
      if (kind === 'pin') {
        const m = checkedValues(form, 's-model')[0];
        if (!m) return fail(t('sched.pick_model'));
        body.model = m;
        const nodes = (models.find((x) => x.id === m) || { nodes: [] }).nodes;
        if (nodes.length > 1) body.node = d.node || nodes[0];
      }
      if (kind === 'exclusive') {
        Object.assign(body, { groups: checkedValues(form, 's-group'), users: list(d.users) });
        if (k && k.kind === 'exclusive' && k.keys.length) body.keys = k.keys;
      }
      if (kind === 'window') {
        body.models = checkedValues(form, 's-model');
        if (!body.models.length) return fail(t('sched.pick_models'));
      }
      if (kind === 'maintenance') {
        body.node = checkedValues(form, 's-maint-node')[0];
        if (!body.node) return fail(t('sched.pick_node'));
      }
      if (!d.from || !d.until) return fail(t('sched.need_times'));
      const span = new Date(d.until) - new Date(d.from);
      if (span <= 0) return fail(t('sched.end_after_start'));
      if (d.repeat === 'none') Object.assign(body, { from: apiTime(d.from), until: apiTime(d.until) });
      else {
        if (span > 86400000) return fail(t('sched.max_24h'));
        if (d.repeat_until && d.repeat_until < dateOf(d.from)) return fail(t('sched.repeat_before_start'));
        const wholeDay = span === 86400000 && timeOf(d.from) === '00:00';
        if (span === 86400000 && !wholeDay) return fail(t('sched.whole_day'));
        Object.assign(body, {
          weekly: legacyDays && legacyDays.includes(weekdayOf(d.from)) ? legacyDays.join(',') : weekdayOf(d.from), time: wholeDay ? undefined : timeOf(d.from) + '-' + timeOf(d.until),
          every: Number(d.every), from: dateOf(d.from), until: dayAfter(d.repeat_until),
        });
      }
      // Fehler bleiben im Overlay, damit die Eingaben erhalten bleiben
      try {
        const saved = await api(entry ? 'PUT' : 'POST', '/schedule' + (entry ? '/' + entry.id : ''), body);
        close();
        state.flash = { kind: 'ok', text: t(entry ? 'sched.changed' : 'sched.created', { subject: saved.subject, describe: saved.describe }) };
        render();
      } catch (e) {
        fail(e.message);
      }
    },
  },
  h('div', { class: 'field-group' }, h('span', { class: 'label' }, t('sched.kind')),
    segmented('s-kind', [['pin', t('sched.kind_pin')], ['exclusive', t('kind.exclusive')], ['window', t('kind.window')], ['maintenance', t('kind.maintenance')]], kind, (v) => { kind = v; showSubject(); })),
  subject,
  h('div', { class: 'fields' },
    h('div', { class: 'field-group' }, h('label', { for: 's-from' }, t('sched.start')), fromInput),
    h('div', { class: 'field-group' }, h('label', { for: 's-until' }, t('rec.end')), untilInput)),
  h('div', { class: 'field-group' }, h('label', { for: 's-repeat' }, t('sched.repeat')), repeat),
  weekly,
  h('div', { class: 'field-group' }, h('label', { for: 's-note' }, t('cal.note')),
    h('input', { id: 's-note', name: 'note', class: 'field', placeholder: t('sched.note_placeholder'), value: entry ? entry.note : '' })),
  h('span', { class: 'hint' }, t('sched.reject_hint')),
  error,
  h('div', { class: 'actions' },
    h('button', { class: 'btn', type: 'button', onclick: close }, t('common.cancel')),
    h('button', { class: 'btn primary', type: 'submit' }, entry ? t('common.save_changes') : t('common.save'))));
  return form;
}

/** Overlay über der Seite; schließt mit Escape, Klick daneben oder close() */
function openOverlay(title, content) {
  closeOverlays();
  const previous = document.activeElement;
  const titleId = 'overlay-title';
  const backdrop = h('div', { class: 'overlay' });
  const close = () => {
    backdrop.remove();
    document.removeEventListener('keydown', onKey);
    if (previous && previous.focus) previous.focus();
  };
  const onKey = (e) => { if (e.key === 'Escape') close(); };
  const dialog = h('div', { class: 'dialog card', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': titleId },
    h('div', { class: 'card-head' }, h('h2', { id: titleId }, title),
      h('button', { class: 'btn icon', type: 'button', 'aria-label': t('common.close'), onclick: close }, '×')),
    content(close));
  backdrop.append(dialog);
  backdrop.addEventListener('pointerdown', (e) => { if (e.target === backdrop) close(); });
  document.addEventListener('keydown', onKey);
  backdrop.close = close;
  document.body.append(backdrop);
  const first = dialog.querySelector('input:not([type=hidden]), select, textarea, button:not(.icon)');
  if (first) first.focus();
  return close;
}

function closeOverlays() {
  for (const o of document.querySelectorAll('.overlay')) o.close();
}

// ---------- DSGVO ----------

async function gdprPage() {
  const users = await api('GET', '/users');
  const names = h('datalist', { id: 'gdpr-users' }, users.map((u) => h('option', { value: u.username }, u.email || '')));
  const find = (name) => users.find((u) => u.username === name.trim());

  const reportError = h('div', { class: 'notice error', role: 'alert', hidden: true });
  const reportForm = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const name = formData(reportForm).username;
      if (!find(name)) { reportError.textContent = t('gdpr.no_user', { name }); reportError.hidden = false; return; }
      reportError.hidden = true;
      // Eigene Seite zum Drucken; sie lädt nichts nach und hat keine Skripte.
      const a = h('a', { href: '/omega/api/gdpr/' + encodeURIComponent(name.trim()) + '/report', target: '_blank', rel: 'noopener' });
      document.body.append(a);
      a.click();
      a.remove();
    },
  },
  h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'gdpr-report-user' }, t('login.username')),
    h('input', { id: 'gdpr-report-user', name: 'username', class: 'field mono', list: 'gdpr-users', required: true, autocomplete: 'off' }))),
  reportError,
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('gdpr.report'))));

  const deleteError = h('div', { class: 'notice error', role: 'alert', hidden: true });
  const deleteForm = h('form', {
    onsubmit: async (e) => {
      e.preventDefault();
      const name = formData(deleteForm).username.trim();
      const u = find(name);
      const fail = (text) => { deleteError.textContent = text; deleteError.hidden = false; };
      if (!u) return fail(t('gdpr.no_user', { name }));
      if (u.role === 'admin') return fail(t('gdpr.no_admin'));
      deleteError.hidden = true;
      try {
        confirmDeletion(u, await api('GET', '/gdpr/' + encodeURIComponent(name)));
      } catch (err) {
        fail(err.message);
      }
    },
  },
  h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'gdpr-delete-user' }, t('login.username')),
    h('input', { id: 'gdpr-delete-user', name: 'username', class: 'field mono', list: 'gdpr-users', required: true, autocomplete: 'off' }))),
  deleteError,
  h('div', { class: 'actions' }, h('button', { class: 'btn danger', type: 'submit' }, t('gdpr.delete_button'))));

  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.gdpr'), t('gdpr.sub')),
    names,
    h('section', { class: 'card' }, h('h2', {}, t('gdpr.report_title')),
      h('p', { class: 'muted' }, t('gdpr.report_text')),
      reportForm),
    h('section', { class: 'card' }, h('h2', {}, t('gdpr.delete_title')),
      h('p', { class: 'muted' }, t('gdpr.delete_text')),
      deleteForm));
}

/** Zwei Rückfragen: erst Ja oder Nein mit dem, was gelöscht wird, dann das Bestätigungswort */
function confirmDeletion(u, r) {
  // Das Wort der Sprache; der Server nimmt das jeder Sprache an
  const WORD = t('gdpr.confirm_word');
  const lines = [
    tn('gdpr.count.keys', r.keys.length),
    tn('gdpr.count.sessions', r.sessions.length),
    tn('gdpr.count.requests', r.usage.length + r.usage_summary.reduce((a, l) => a + l.requests, 0)),
    tn('gdpr.count.counters', r.counters.length),
    tn('gdpr.count.recordings', r.recordings.length),
    tn('gdpr.count.memberships', r.memberships.length),
    tn('gdpr.count.notifications', r.outbox.length),
  ];
  const kept = [
    r.owned_groups.length ? tn('gdpr.kept.groups', r.owned_groups.length) : null,
    r.quotas_owned.length ? tn('gdpr.kept.quotas', r.quotas_owned.length) : null,
    r.audit.length ? tn('gdpr.kept.audit', r.audit.length) : null,
    r.schedule.length ? tn('gdpr.kept.schedule', r.schedule.length) : null,
  ].filter(Boolean);

  openOverlay(t('gdpr.delete_confirm_title', { name: u.username }), (close) => h('div', { class: 'stack small' },
    h('div', { class: 'notice error' }, h('b', {}, t('gdpr.irreversible'))),
    h('p', {}, tx('gdpr.deleted_are', { account: h('span', { class: 'mono' }, u.username), email: u.email ? ' (' + u.email + ')' : '' })),
    h('ul', {}, lines.map((l) => h('li', {}, l))),
    kept.length ? h('ul', {}, kept.map((l) => h('li', {}, l))) : null,
    h('span', { class: 'hint' }, t('gdpr.tip')),
    h('div', { class: 'actions' },
      h('button', { class: 'btn', type: 'button', onclick: close }, t('gdpr.no_cancel')),
      h('button', { class: 'btn danger', type: 'button', onclick: () => { close(); typeToConfirm(); } }, t('gdpr.yes_delete')))));

  function typeToConfirm() {
    openOverlay(t('gdpr.confirm_title'), (close) => {
      const error = h('div', { class: 'notice error', role: 'alert', hidden: true });
      const input = h('input', { id: 'gdpr-confirm', name: 'confirm', class: 'field mono', autocomplete: 'off', spellcheck: 'false' });
      const submit = h('button', { class: 'btn danger', type: 'submit', disabled: true }, t('gdpr.final_delete'));
      input.addEventListener('input', () => { submit.disabled = input.value !== WORD; });
      const form = h('form', {
        class: 'stack small',
        onsubmit: async (e) => {
          e.preventDefault();
          if (input.value !== WORD) return;
          try {
            const d = await api('POST', '/gdpr/' + encodeURIComponent(u.username) + '/delete', { confirm: input.value });
            close();
            state.flash = { kind: 'ok', text: t('gdpr.deleted', { name: u.username, keys: num(d.keys), usage: num(d.usage), recordings: num(d.recordings), sessions: num(d.sessions), audit: num(d.audit_pseudonymized) }) };
            render();
          } catch (err) {
            error.textContent = err.message;
            error.hidden = false;
          }
        },
      },
      h('div', { class: 'notice error' }, h('b', {}, t('gdpr.last_warning') + ' '), tx('gdpr.last_warning_text', { name: h('span', { class: 'mono' }, u.username) })),
      h('div', { class: 'field-group' }, h('label', { for: 'gdpr-confirm' }, tx('gdpr.type_word', { word: h('b', { class: 'mono' }, WORD) })), input),
      error,
      h('div', { class: 'actions' }, h('button', { class: 'btn', type: 'button', onclick: close }, t('common.cancel')), submit));
      return form;
    });
  }
}

// ---------- Benutzer ----------

async function usersPage() {
  const users = await api('GET', '/users');
  const search = h('input', { type: 'search', class: 'field', placeholder: t('users.search_placeholder'), 'aria-label': t('users.search'), value: state.userSearch || '' });
  const hideBlocked = h('input', { type: 'checkbox', id: 'hide-blocked', checked: state.hideBlocked });
  const count = h('span', { class: 'muted' });
  const patch = (u, body, done) => act(() => api('PATCH', '/users/' + encodeURIComponent(u.username), body), done);
  const userName = h('input', { id: 'u-name', name: 'username', class: 'field mono', required: true });
  const userMail = h('input', { id: 'u-mail', name: 'email', type: 'email', class: 'field' });
  const form = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const d = formData(form);
      act(async () => {
        await api('POST', '/users', { username: d.username, email: optional(d.email), role: d.role });
        // Passwörter ungekürzt, formData schneidet Leerzeichen ab
        const start = form.querySelector('#u-pw').value;
        if (start) await api('POST', '/users/' + encodeURIComponent(d.username) + '/password', { password: start });
      }, t('users.created', { name: d.username }));
    },
  },
  h('div', { class: 'fields' },
    h('div', { class: 'field-group' }, h('label', { for: 'u-name' }, t('login.username')), userName, directorySuggest(userName, (p) => { if (p.email) userMail.value = p.email; })),
    h('div', { class: 'field-group' }, h('label', { for: 'u-mail' }, t('col.email')), userMail),
    h('div', { class: 'field-group' }, h('label', { for: 'u-role' }, t('col.role')),
      h('select', { id: 'u-role', name: 'role', class: 'field' }, Object.entries(ROLE).map(([v, l]) => h('option', { value: v }, l)))),
    h('div', { class: 'field-group' }, h('label', { for: 'u-pw' }, t('users.start_password')), h('input', { id: 'u-pw', name: 'password', type: 'password', class: 'field', autocomplete: 'new-password', minlength: (state.me.auth && state.me.auth.min_password_length) || 10 }))),
  h('span', { class: 'hint' }, ({
    ldap: t('users.hint_ldap'),
    local: t('users.hint_local'),
  })[state.me.auth && state.me.auth.registration] || t(authAllows('magic_link') ? 'users.hint_none_magic' : 'users.hint_none')),
  h('div', { class: 'actions' }, h('button', { class: 'btn primary', type: 'submit' }, t('users.create'))));
  const me = state.me.user;
  const userRows = h('tbody', {});
  const pages = pager('users', (part) => userRows.replaceChildren(...part.map(userRow)));
  const page = h('div', { class: 'stack' },
    head(t('section.admin'), t('page.users'), tn('users.accounts', users.length)),
    h('section', { class: 'card' },
      h('div', { class: 'toolbar' }, search, h('label', { class: 'check', for: 'hide-blocked' }, hideBlocked, t('users.hide_blocked')), count),
      h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('col.user')), h('th', {}, t('col.email')), h('th', {}, t('col.role')), h('th', {}, t('col.groups')), h('th', {}, t('cal.state')), h('th', {}, h('span', { class: 'sr-only' }, t('col.actions'))))),
      userRows)),
      pages.nav),
    h('section', { class: 'card' }, h('h2', {}, t('users.new')), form));
  function update(fromStart) {
    state.userSearch = search.value;
    state.hideBlocked = hideBlocked.checked;
    const q = search.value.trim().toLowerCase();
    const shown = users.filter((u) => (!hideBlocked.checked || (!u.blocked && u.active))
      && (!q || [u.username, u.email, ...u.groups].some((v) => v && v.toLowerCase().includes(q))));
    count.textContent = t('common.of', { a: num(shown.length), b: num(users.length) });
    pages.set(shown, fromStart);
  }
  function userRow(u) {
    return h('tr', { class: u.blocked || !u.active ? 'dim' : null },
        h('td', { class: 'mono' }, u.username), h('td', {}, u.email || '–'),
        h('td', {}, h('select', { class: 'field', 'aria-label': t('users.role_of', { name: u.username }), onchange: (e) => patch(u, { role: e.target.value }, t('users.role_changed', { name: u.username, role: ROLE[e.target.value] })) },
          Object.entries(ROLE).map(([v, l]) => h('option', { value: v, selected: v === u.role }, l)))),
        h('td', { class: 'wrap' }, u.groups.join(', ') || '–'),
        h('td', {}, u.blocked ? h('span', { class: 'chip bad' }, t('member.locked')) : !u.active ? h('span', { class: 'chip bad' }, t('member.disabled')) : h('span', { class: 'chip good' }, t('key.active'))),
        h('td', {}, u.id === me.id ? null : h('div', { class: 'actions' },
          h('button', { class: 'btn small' + (u.blocked ? '' : ' danger'), type: 'button', onclick: () => patch(u, { blocked: !u.blocked }, t(u.blocked ? 'users.unblocked' : 'users.blocked', { name: u.username })) }, u.blocked ? t('users.unblock') : t('users.block')),
          h('button', { class: 'btn small', type: 'button', title: t('users.reset_title'), onclick: () => {
            if (confirm(t('users.reset_confirm', { name: u.username }))) act(() => api('DELETE', '/users/' + encodeURIComponent(u.username) + '/auth'), t('users.reset_done', { name: u.username }));
          } }, t('users.reset')))));
  }
  search.addEventListener('input', () => update(true));
  hideBlocked.addEventListener('change', () => update(true));
  update();
  return page;
}

// ---------- Audit-Log ----------

// Das Audit-Log wächst ohne Ende; der Server liefert es seitenweise und sucht selbst.
const AUDIT_PAGE = 100;

async function auditPage() {
  const outbox = await api('GET', '/outbox');
  const search = h('input', { type: 'search', class: 'field', placeholder: t('audit.search_placeholder'), 'aria-label': t('audit.search'), value: state.auditSearch || '' });
  const auditRows = h('tbody', {});
  const nav = h('nav', { class: 'pager', 'aria-label': t('pager.label') });
  const empty = h('p', { class: 'empty', hidden: true }, t('audit.none'));
  let asked = 0;
  /** Eine Seite holen; eine Zeile mehr zeigt, ob es danach weitergeht */
  async function load(scroll) {
    const q = search.value.trim();
    const page = state.pages.audit || 0;
    const ask = ++asked;
    let path = '/audit?limit=' + (AUDIT_PAGE + 1) + '&offset=' + page * AUDIT_PAGE;
    if (q) {
      // Auch die übersetzten Beschriftungen der Vorgänge und Akteure finden
      const lq = q.toLowerCase();
      const codes = Object.entries({ ...ACTIONS, ...ACTORS }).filter(([, l]) => l && l.toLowerCase().includes(lq)).map(([c]) => c);
      path += '&q=' + encodeURIComponent(q) + (codes.length ? '&match=' + encodeURIComponent(codes.join(',')) : '');
    }
    let entries;
    try { entries = await api('GET', path); } catch (e) { state.flash = { kind: 'error', text: e.message }; return render(); }
    if (ask !== asked) return; // inzwischen weitergetippt
    // Hinter dem Ende (die Einträge wurden weniger): zurück auf die erste Seite
    if (!entries.length && page > 0) { state.pages.audit = 0; return load(scroll); }
    const more = entries.length > AUDIT_PAGE;
    entries = entries.slice(0, AUDIT_PAGE);
    auditRows.replaceChildren(...entries.map((e) => h('tr', {},
      h('td', { class: 'mono muted' }, when(e.ts)), h('td', { class: 'mono' }, actor(e.actor)),
      h('td', {}, ACTIONS[e.action] || e.action, uncTag(e.action.includes('uncensored'))), h('td', { class: 'wrap' }, e.detail))));
    empty.hidden = entries.length > 0;
    nav.hidden = page === 0 && !more;
    const from = page * AUDIT_PAGE + 1;
    pagerBar(nav, page > 0, more, t('pager.range', { from: num(from), to: num(from + entries.length - 1) }),
      (d) => { state.pages.audit = page + d; load(true); });
    if (scroll) scrollToList(nav);
  }
  let typing = null;
  search.addEventListener('input', () => {
    state.auditSearch = search.value;
    state.pages.audit = 0;
    clearTimeout(typing);
    typing = setTimeout(() => load(false), 250);
  });
  load(false);
  const outboxList = h('ol', { class: 'events' });
  const outboxPages = pager('outbox', (part) => outboxList.replaceChildren(...part.map((m) => h('li', {},
    h('span', { class: 'mono' }, when(m.ts)), h('span', {}, h('b', {}, m.subject), ' ' + t('audit.to') + ' ', h('span', { class: 'mono' }, m.to || t('audit.no_address')),
      m.error ? h('span', { class: 'hint' }, ' · ' + t('audit.attempts', { n: m.attempts, error: m.error })) : null)))), 10);
  outboxPages.set(outbox.slice().reverse());
  const prune = h('form', {
    onsubmit: (e) => {
      e.preventDefault();
      const days = Number(formData(prune).days);
      if (!confirm(t('audit.prune_confirm', { days }))) return;
      act(() => api('POST', '/usage/prune', { older_than_days: days }), (r) => t('audit.pruned', { n: num(r.deleted) }));
    },
  },
  h('div', { class: 'fields' }, h('div', { class: 'field-group' }, h('label', { for: 'prune-days' }, t('audit.older_than')),
    h('input', { id: 'prune-days', name: 'days', type: 'number', min: 0, class: 'field mono', value: '180', required: true }))),
  h('span', { class: 'hint' }, t('audit.prune_hint')),
  h('div', { class: 'actions' }, h('button', { class: 'btn danger', type: 'submit' }, t('audit.prune'))));
  return h('div', { class: 'stack' },
    head(t('section.admin'), t('page.audit'), t('audit.sub')),
    h('div', { class: 'row top' },
      h('section', { class: 'card grow' }, h('h2', {}, t('audit.prune_title')), prune),
      h('section', { class: 'card grow' }, h('h2', {}, t('audit.outbox')),
        h('span', { class: 'hint' }, t('audit.outbox_hint')),
        outbox.length ? [outboxList, outboxPages.nav] : h('p', { class: 'empty' }, t('audit.outbox_empty')))),
    h('section', { class: 'card' },
      h('div', { class: 'toolbar' }, search),
      h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, h('th', {}, t('audit.time')), h('th', {}, t('audit.who')), h('th', {}, t('audit.action')), h('th', {}, t('audit.details')))),
      auditRows)),
      empty, nav));
}

// Die Vorgänge des Audit-Logs; die Beschriftung steht in der Sprachdatei unter action.<Vorgang>
const ACTIONS = labels('action', ['login', 'login.failed', 'login.magic', 'session.create', 'session.revoke',
  'user.create', 'user.role', 'user.block', 'user.unblock', 'user.register', 'user.register.pending', 'auth.totp.add', 'auth.totp.remove',
  'auth.passkey.add', 'auth.passkey.remove', 'auth.reset', 'auth.recovery.create', 'auth.recovery.use', 'user.enroll',
  'user.deactivate', 'user.activate', 'user.password', 'user.language', 'group.create', 'group.delete', 'group.add', 'group.remove',
  'quota.create', 'quota.create.uncensored', 'quota.remove', 'key.create', 'key.create.uncensored', 'key.revoke', 'key.quota',
  'uncensored.mark', 'uncensored.unmark', 'uncensored.grant', 'uncensored.revoke', 'confirm.failed', 'model.info',
  'schedule.add', 'schedule.update', 'schedule.remove', 'model.load', 'model.unload', 'model.load_failed', 'pin.load_failed',
  'recording.start', 'recording.end', 'recording.ready', 'recording.download', 'recording.delete', 'usage.prune',
  'gdpr.report', 'gdpr.delete', 'node.out', 'node.in', 'maintenance.start', 'maintenance.end']);
const ACTORS = labels('actor', ['system', 'scheduler', 'cli']);
const actor = (a) => ACTORS[a] || a;

// Erst die Sprache, dann die Seite; /me kann danach noch auf die des Kontos umschalten
useLanguage(rememberedLanguage() || installLang).finally(render);
