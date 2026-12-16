// Rendertest der Oberfläche: führt proxy/ui/app.js in jsdom gegen einen laufenden Proxy aus,
// meldet sich als admin, dozent und student an (Passwort 1234, siehe tests/multispark/demo.sh)
// und rendert jede Seite, die die Rolle sieht. Fehler im JavaScript und Fehlermeldungen auf der
// Seite lassen den Test scheitern.
//
//   cd tests/ui && npm install && node render_test.js http://127.0.0.1:8000
'use strict';

const fs = require('fs');
const path = require('path');
const { JSDOM } = require('jsdom');

const BASE = process.argv[2] || 'http://127.0.0.1:8000';
const UI = process.env.OMEGA_UI_DIR || path.join(__dirname, '..', '..', 'proxy', 'ui');
const html = fs.readFileSync(path.join(UI, 'index.html'), 'utf8').replace(/<script[^>]*><\/script>/, '');
const code = fs.readFileSync(path.join(UI, 'app.js'), 'utf8');

const PAGES = {
  admin: ['', 'keys', 'apps', 'account', 'groups', 'groupkeys', 'group/ki-praktikum', 'quota/1', 'status', 'catalog', 'uncensored', 'schedule', 'users', 'allkeys', 'allgroups', 'audit', 'usage', 'usage/detail', 'gdpr', 'public', 'public/nutzung', 'public/kalender'],
  dozent: ['', 'keys', 'apps', 'account', 'groups', 'groupkeys', 'group/ki-praktikum', 'quota/1', 'public'],
  student: ['', 'keys', 'apps', 'account', 'quota/1', 'public'],
};

async function login(user) {
  const res = await fetch(BASE + '/omega/api/login', {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ username: user, password: '1234' }),
  });
  if (!res.ok) throw new Error(`Anmeldung ${user}: ${res.status}`);
  return res.headers.get('set-cookie').split(';')[0];
}

/** Lädt die Oberfläche in jsdom; fetch geht mit dem Cookie an den Proxy und merkt sich
 *  Cookies, die der Proxy setzt (Anmelden, Abmelden). */
function browser(cookie, hash) {
  const errors = [];
  const dom = new JSDOM(html, { url: BASE + '/omega/' + hash, runScripts: 'outside-only', pretendToBeVisual: true });
  const w = dom.window;
  let jar = cookie;
  w.pending = 0;
  w.fetch = async (url, opts = {}) => {
    w.pending++;
    try {
      const res = await fetch(BASE + url, { ...opts, headers: { ...(opts.headers || {}), ...(jar ? { Cookie: jar } : {}) } });
      const set = res.headers.get('set-cookie');
      if (set) jar = /Max-Age=0/.test(set) ? null : set.split(';')[0];
      return res;
    } finally {
      // Erst nach der Verarbeitung der Antwort als erledigt zählen
      setTimeout(() => w.pending--, 0);
    }
  };
  w.confirm = () => false;
  w.prompt = () => null;
  w.addEventListener('error', (e) => errors.push(e.message));
  w.console.error = (...a) => errors.push(a.join(' '));
  w.addEventListener('unhandledrejection', (e) => errors.push(String(e.reason && e.reason.stack || e.reason)));
  try { w.eval(code); } catch (e) { errors.push(e.stack); }
  return { w, errors };
}

/** Wartet, bis die Seite fertig ist: keine offene Anfrage, kein "Lädt …", DOM eine Weile ruhig. */
async function settle(w) {
  let last = '';
  for (let i = 0; i < 150; i++) {
    await new Promise((r) => setTimeout(r, 100));
    const now = w.document.body.innerHTML;
    if (now === last && !w.pending && !w.document.querySelector('.loading')) return;
    last = now;
  }
}

function summary(w) {
  const d = w.document;
  const h1 = d.querySelector('h1');
  const errorsOnPage = [...d.querySelectorAll('.notice.error')].map((e) => e.textContent).filter(Boolean);
  const nav = [...d.querySelectorAll('.nav a')].map((a) => a.textContent);
  return {
    title: h1 ? h1.textContent : '(ohne Überschrift)',
    rows: d.querySelectorAll('tbody tr').length,
    cards: d.querySelectorAll('.card').length,
    nav,
    errorsOnPage,
  };
}

async function main() {
  let failures = 0;
  const fail = (m) => { failures++; console.log('   FEHLER ' + m); };

  // Ohne Anmeldung: Anmeldeseite und öffentliches Dashboard
  for (const hash of ['#/login', '#/public', '#/keys']) {
    const { w, errors } = browser(null, hash);
    await settle(w);
    const s = summary(w);
    const ok = !errors.length && !s.errorsOnPage.length;
    console.log(`   ${ok ? 'OK ' : '   '} ohne Anmeldung ${hash.padEnd(16)} → ${s.title}`);
    if (!ok) fail(`${hash}: ${[...errors, ...s.errorsOnPage].join(' | ')}`);
    if (hash === '#/keys' && s.title !== 'Anmelden') fail('ohne Anmeldung muss #/keys zur Anmeldung führen');
  }

  for (const [user, pages] of Object.entries(PAGES)) {
    const cookie = await login(user);
    console.log(`${user}:`);
    for (const page of pages) {
      const { w, errors } = browser(cookie, '#/' + page);
      await settle(w);
      const s = summary(w);
      const ok = !errors.length && !s.errorsOnPage.length;
      console.log(`   ${ok ? 'OK ' : '   '} #/${page.padEnd(20)} → ${s.title.padEnd(26)} ${s.cards} Karten, ${s.rows} Zeilen`);
      if (!ok) fail(`${user} #/${page}: ${[...errors, ...s.errorsOnPage].join(' | ')}`);
      if (page === '') console.log(`        Navigation: ${s.nav.join(' · ')}`);
      w.close();
    }
    // Was die Rolle nicht sehen darf, führt zurück zur Übersicht.
    if (user === 'student') {
      const { w } = browser(cookie, '#/users');
      await settle(w);
      if (summary(w).title !== 'Übersicht') fail('student darf #/users nicht sehen');
      else console.log('   OK  #/users ohne Recht → Übersicht');
    }
  }

  console.log('Abläufe:');
  await flows(fail);
  console.log('ERGEBNIS:', failures ? `${failures} Fehler` : 'alles bestanden');
  process.exit(failures ? 1 : 0);
}

// ---------- Abläufe: Formulare ausfüllen, abschicken, Ergebnis prüfen ----------

const $ = (w, sel) => w.document.querySelector(sel);
const text = (w) => w.document.body.textContent;
function check(w, sel) {
  const el = $(w, sel);
  if (!el) throw new Error('Auswahl fehlt: ' + sel);
  el.checked = true;
  el.dispatchEvent(new w.Event('change', { bubbles: true }));
}
function local(date) {
  const p = (n) => String(n).padStart(2, '0');
  return date.getFullYear() + '-' + p(date.getMonth() + 1) + '-' + p(date.getDate()) + 'T' + p(date.getHours()) + ':' + p(date.getMinutes());
}
function set(w, sel, value) {
  const el = $(w, sel);
  if (!el) throw new Error('Feld fehlt: ' + sel);
  el.value = value;
  el.dispatchEvent(new w.Event('change', { bubbles: true }));
}
async function submit(w, sel) {
  $(w, sel).closest('form').dispatchEvent(new w.Event('submit', { bubbles: true, cancelable: true }));
  await settle(w);
}
/** Knopf mit diesem Text, optional in der Tabellenzeile, die `row` enthält */
async function click(w, label, row) {
  const scope = row ? [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes(row)) : w.document;
  const b = scope && [...scope.querySelectorAll('button, a.btn')].find((x) => x.textContent.trim() === label);
  if (!b) throw new Error(`Knopf „${label}“${row ? ' in Zeile ' + row : ''} fehlt`);
  b.dispatchEvent(new w.MouseEvent('click', { bubbles: true, cancelable: true }));
  await settle(w);
}

async function flows(fail) {
  const tag = String(Date.now() % 100000);
  const step = async (name, fn) => {
    try {
      const detail = await fn();
      console.log(`   OK  ${name}${detail ? ' (' + detail + ')' : ''}`);
    } catch (e) {
      fail(`${name}: ${e.message}`);
    }
  };
  const expect = (cond, message) => { if (!cond) throw new Error(message); };

  await step('auf der Anmeldeseite schalten die Knöpfe zwischen Auslastung und Zeitplan', async () => {
    const { w, errors } = browser(null, '#/login');
    await settle(w);
    expect(w.document.querySelector('.login-public'), 'das öffentliche Panel fehlt auf der Anmeldeseite');
    expect(!w.document.querySelector('.cal'), 'der Kalender steht schon vor dem Umschalten');
    await click(w, 'Zeitplan');
    expect(w.document.querySelector('.cal'), 'der Kalender kommt nicht: ' + summary(w).errorsOnPage.join());
    expect(w.document.querySelector('#user'), 'das Anmeldeformular ist beim Umschalten weg');
    expect(w.location.hash === '#/login', 'die Adresse hat sich geändert: ' + w.location.hash);
    await click(w, 'Auslastung');
    expect(!w.document.querySelector('.cal'), 'der Kalender bleibt nach dem Zurückschalten stehen');
    expect(w.document.body.textContent.includes('Speicher gerade'), 'die Auslastung kommt nicht zurück');
    expect(!errors.length, 'Fehler: ' + errors.join(' | '));
    w.close();
  });

  await step('Anmelden und Abmelden über die Formulare', async () => {
    const { w } = browser(null, '#/login');
    await settle(w);
    set(w, '#user', 'student');
    check(w, 'input[name="login-way"][value="password"]');
    set(w, '#password', '1234');
    await submit(w, '#user');
    expect(summary(w).title === 'Übersicht', 'nach dem Anmelden: ' + summary(w).title);
    await click(w, 'Abmelden');
    expect(summary(w).title === 'Anmelden', 'nach dem Abmelden: ' + summary(w).title);
  });

  const student = await login('student');
  await step('student legt einen Key an und sieht ihn einmal', async () => {
    const { w } = browser(student, '#/keys');
    await settle(w);
    set(w, '#key-name', 'flow-' + tag);
    await submit(w, '#key-name');
    const code = $(w, '.secret code');
    expect(code && code.textContent.startsWith('omega-'), 'kein neuer Key sichtbar: ' + summary(w).errorsOnPage.join());
    return code.textContent.slice(0, 14) + '…';
  });
  await step('student startet eine Aufzeichnung', async () => {
    const { w } = browser(student, '#/keys');
    await settle(w);
    w.prompt = () => '2';
    await click(w, 'Aufzeichnen', 'flow-' + tag);
    const row = [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes('flow-' + tag));
    expect(row && row.textContent.includes('zeichnet auf: noch 2 von 2'), 'Stand fehlt: ' + (row && row.textContent));
  });

  await step('student widerruft einen Key, der dann ausgeblendet ist', async () => {
    const { w } = browser(student, '#/keys');
    await settle(w);
    set(w, '#key-name', 'weg-' + tag);
    await submit(w, '#key-name');
    w.confirm = () => true;
    await click(w, 'Widerrufen', 'weg-' + tag);
    const hide = $(w, '#hide-revoked');
    const visible = () => [...w.document.querySelectorAll('tr')].some((tr) => tr.textContent.includes('weg-' + tag));
    expect(hide && hide.checked && !visible(), 'widerrufener Key nicht ausgeblendet');
    hide.checked = false;
    hide.dispatchEvent(new w.Event('change'));
    expect(visible(), 'widerrufener Key lässt sich nicht einblenden');
  });

  const dozent = await login('dozent');
  await step('dozent legt eine Gruppe an, nimmt student auf und teilt ein Kontingent zu', async () => {
    const { w } = browser(dozent, '#/groups');
    await settle(w);
    set(w, '#group-name', 'flow-' + tag);
    await submit(w, '#group-name');
    expect(summary(w).title === 'flow-' + tag, 'Gruppenseite fehlt: ' + summary(w).title);
    set(w, '#members', 'student');
    await submit(w, '#members');
    expect(text(w).includes('student: aufgenommen'), 'Aufnahme nicht bestätigt');
    set(w, '#q-name', 'flow-kontingent-' + tag);
    set(w, '#q-tokens_day', '1000');
    await submit(w, '#q-name');
    expect(text(w).includes('flow-kontingent-' + tag + '“ angelegt'), 'Kontingent nicht bestätigt: ' + summary(w).errorsOnPage.join());
  });

  const admin = await login('admin');
  await step('admin legt im Kalender ein Modellzeitfenster an und entfernt es', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    // Heute von 10 bis 12 Uhr aufziehen (22 px je Stunde)
    const col = w.document.querySelectorAll('.cal-col')[(new Date().getDay() + 6) % 7];
    const pointer = (type, hour) => col.dispatchEvent(new w.MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientY: hour * 22 }));
    pointer('pointerdown', 10.2);
    pointer('pointermove', 11.9);
    pointer('pointerup', 11.9);
    expect(w.document.querySelector('.overlay [role=dialog]'), 'Overlay öffnet sich nicht');
    expect($(w, '#s-from').value.endsWith('T10:00') && $(w, '#s-until').value.endsWith('T12:00'),
      'Zeitraum nicht übernommen: ' + $(w, '#s-from').value + ' – ' + $(w, '#s-until').value);
    check(w, 'input[name="s-kind"][value="window"]');
    check(w, 'input[name="s-model"][value="ollama/smollm2:135m"]');
    const now = new Date();
    set(w, '#s-from', local(new Date(now.getTime() + 3600000)));
    set(w, '#s-until', local(new Date(now.getTime() + 2 * 3600000)));
    set(w, '#s-note', 'flow-' + tag);
    await submit(w, '#s-note');
    expect(!w.document.querySelector('.overlay'), 'Overlay bleibt offen: ' + (w.document.querySelector('.overlay .notice') || {}).textContent);
    expect([...w.document.querySelectorAll('tbody tr')].some((tr) => tr.textContent.includes('flow-' + tag)), 'Eintrag fehlt: ' + summary(w).errorsOnPage.join());
    const ev = [...w.document.querySelectorAll('.cal .ev.window')].find((e) => e.textContent.includes('flow-' + tag));
    expect(ev, 'Eintrag fehlt im Kalender');
    ev.click();
    const remove = [...w.document.querySelectorAll('.overlay button')].find((b) => b.textContent === 'Entfernen');
    expect(remove, 'Overlay mit Details fehlt');
    remove.click();
    await settle(w);
    expect(![...w.document.querySelectorAll('tbody tr')].some((tr) => tr.textContent.includes('flow-' + tag)), 'Eintrag noch da');
  });
  await step('admin legt einen 14-tägigen Termin an, sieht sich als Ersteller und bearbeitet ihn', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    await click(w, 'Neuer Eintrag');
    check(w, 'input[name="s-kind"][value="window"]');
    check(w, 'input[name="s-model"][value="ollama/smollm2:135m"]');
    set(w, '#s-from', '2027-01-05T10:00');
    set(w, '#s-until', '2027-01-05T12:00');
    set(w, '#s-repeat', 'weekly');
    set(w, '#s-every', '2');
    set(w, '#s-repeat-until', '2027-02-09');
    set(w, '#s-note', 'takt-' + tag);
    await submit(w, '#s-note');
    const row = () => [...w.document.querySelectorAll('tbody tr')].find((tr) => /takt-(neu-)?/.test(tr.textContent) && tr.textContent.includes(tag));
    expect(row(), 'Eintrag fehlt: ' + ((w.document.querySelector('.overlay .notice') || {}).textContent || summary(w).errorsOnPage.join()));
    expect(row().textContent.includes('alle 2 Wochen di 10:00-12:00, 2027-01-05 bis einschließlich 2027-02-09'), 'Beschreibung: ' + row().textContent);
    expect(row().textContent.includes('admin'), 'Ersteller fehlt');
    await click(w, 'Bearbeiten', 'takt-' + tag);
    expect($(w, '#s-from').value === '2027-01-05T10:00' && $(w, '#s-every').value === '2' && $(w, '#s-repeat-until').value === '2027-02-09'
      && $(w, 'input[name="s-model"][value="ollama/smollm2:135m"]').checked, 'Formular nicht vorbelegt: ' + $(w, '#s-from').value + ' ' + $(w, '#s-repeat-until').value);
    set(w, '#s-until', '2027-01-05T13:30');
    set(w, '#s-note', 'takt-neu-' + tag);
    await submit(w, '#s-note');
    expect(row() && row().textContent.includes('takt-neu-' + tag) && row().textContent.includes('di 10:00-13:30'), 'nicht geändert: ' + (row() && row().textContent) + ' / ' + ((w.document.querySelector('.overlay .notice') || {}).textContent));
    expect([...w.document.querySelectorAll('tbody tr')].filter((tr) => tr.textContent.includes('takt')).length === 1, 'Eintrag doppelt statt geändert');
    await click(w, 'Entfernen', 'takt-neu-' + tag);
  });
  await step('sich überschneidende Termine teilen sich im Kalender die Breite', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    // Morgen (in der angezeigten Woche ggf. erst nach dem Blättern)
    const t = new Date(Date.now() + 86400000);
    const day = local(t).slice(0, 10);
    const add = async (kind, model, from, until, note) => {
      await click(w, 'Neuer Eintrag');
      check(w, 'input[name="s-kind"][value="' + kind + '"]');
      check(w, 'input[name="s-model"][value="' + model + '"]');
      set(w, '#s-from', day + 'T' + from);
      set(w, '#s-until', day + 'T' + until);
      set(w, '#s-note', note);
      await submit(w, '#s-note');
      expect(!w.document.querySelector('.overlay'), note + ': ' + ((w.document.querySelector('.overlay .notice') || {}).textContent));
    };
    await add('window', 'ollama/smollm2:135m', '10:00', '12:00', 'lage-a-' + tag);
    await add('pin', 'ollama/smollm2:135m', '11:00', '13:00', 'lage-b-' + tag);
    await add('pin', 'ollama/smollm2:135m', '15:00', '16:00', 'lage-c-' + tag);
    if (t.getDay() === 1) await click(w, '›'); // morgen ist Montag: nächste Woche
    const ev = (n) => [...w.document.querySelectorAll('.cal .ev')].find((e) => e.textContent.includes(n));
    const [a, b, c] = ['lage-a-', 'lage-b-', 'lage-c-'].map((n) => ev(n + tag));
    expect(a && b && c, 'Einträge fehlen im Kalender');
    expect(a.style.width.includes('50%') && b.style.width.includes('50%') && a.style.left !== b.style.left,
      'nicht aufgeteilt: ' + [a.style.left, a.style.width, b.style.left, b.style.width].join(' | '));
    expect(c.style.width.includes('100%'), 'freier Termin nicht in voller Breite: ' + c.style.width);
    for (const n of ['lage-a-', 'lage-b-', 'lage-c-']) await click(w, 'Entfernen', n + tag);
  });
  await step('admin trägt eine exklusive Nutzung ein, im Kalender stehen die Namen', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    const t = new Date(Date.now() + 86400000);
    const day = local(t).slice(0, 10);
    await click(w, 'Neuer Eintrag');
    check(w, 'input[name="s-kind"][value="exclusive"]');
    check(w, 'input[name="s-group"][value="ki-praktikum"]');
    set(w, '#s-users', 'student');
    set(w, '#s-from', day + 'T21:00');
    set(w, '#s-until', day + 'T22:00');
    set(w, '#s-note', 'exklusiv-' + tag);
    await submit(w, '#s-note');
    expect(!w.document.querySelector('.overlay'), 'Overlay bleibt offen: ' + ((w.document.querySelector('.overlay .notice') || {}).textContent));
    if (t.getDay() === 1) await click(w, '›'); // morgen ist Montag: nächste Woche
    const ev = [...w.document.querySelectorAll('.cal .ev.exclusive')].find((e) => e.textContent.includes('exklusiv-' + tag));
    expect(ev, 'Eintrag fehlt im Kalender: ' + summary(w).errorsOnPage.join());
    expect(ev.textContent.includes('Gruppe ki-praktikum') && ev.textContent.includes('Benutzer student'),
      'keine Namen im Kalender: ' + ev.textContent);
    expect(!/#\d/.test(ev.textContent), 'Nummern statt Namen: ' + ev.textContent);
    await click(w, 'Entfernen', 'exklusiv-' + tag);
  });
  await step('das öffentliche Dashboard zeigt den Zeitplan, aber keine Personen', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    const t = new Date(Date.now() + 86400000);
    const day = local(t).slice(0, 10);
    await click(w, 'Neuer Eintrag');
    check(w, 'input[name="s-kind"][value="exclusive"]');
    check(w, 'input[name="s-group"][value="ki-praktikum"]');
    set(w, '#s-users', 'student');
    set(w, '#s-from', day + 'T21:00');
    set(w, '#s-until', day + 'T22:00');
    set(w, '#s-note', 'lesbar-' + tag);
    await submit(w, '#s-note');
    const pub = browser(null, '#/public/kalender');
    await settle(pub.w);
    if (t.getDay() === 1) await click(pub.w, '›'); // morgen ist Montag: nächste Woche
    const events = [...pub.w.document.querySelectorAll('.cal .ev.exclusive')];
    expect(events.length === 1, 'erwartet einen exklusiven Eintrag, sind ' + events.length + ': ' + summary(pub.w).errorsOnPage.join());
    expect(events[0].textContent.includes('Exklusiv für einen Benutzer'), 'keine Zahl der Personen: ' + events[0].textContent);
    expect(events[0].textContent.includes('Gruppe ki-praktikum'), 'Gruppenname fehlt: ' + events[0].textContent);
    expect(!events[0].textContent.includes('student'), 'Benutzername ist öffentlich: ' + events[0].textContent);
    expect(!/#\d/.test(events[0].textContent), 'Nummern im öffentlichen Kalender: ' + events[0].textContent);
    const shown = pub.w.document.body.textContent;
    expect(!shown.includes('lesbar-' + tag), 'Anmerkung ist öffentlich');
    expect(!shown.includes('von admin'), 'Ersteller ist öffentlich');
    expect(!pub.errors.length, 'Fehler im öffentlichen Kalender: ' + pub.errors.join(' | '));
    // Die beiden Knöpfe schalten zwischen Auslastung und Kalender um
    await click(pub.w, 'Auslastung');
    expect(!pub.w.document.querySelector('.cal'), 'Kalender bleibt nach dem Umschalten stehen');
    expect(pub.w.document.body.textContent.includes('Speicher gerade'), 'Auslastung fehlt: ' + summary(pub.w).errorsOnPage.join());
    await click(pub.w, 'Zeitplan');
    expect(pub.w.document.querySelector('.cal'), 'Kalender kommt nach dem Umschalten nicht wieder');
    pub.w.close();
    await click(w, 'Entfernen', 'lesbar-' + tag);
  });
  await step('der heutige Tag zeigt eine Linie für die aktuelle Uhrzeit', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    const today = (new Date().getDay() + 6) % 7;
    const cols = [...w.document.querySelectorAll('.cal-col')];
    const line = cols[today].querySelector('.cal-now');
    expect(line, 'Linie fehlt im heutigen Tag');
    const now = new Date();
    const top = (now.getHours() * 60 + now.getMinutes()) / 60 * 22;
    expect(Math.abs(parseFloat(line.style.top) - top) <= 22,
      'Linie bei ' + line.style.top + ', erwartet etwa ' + Math.round(top) + 'px');
    const clock = String(now.getHours()).padStart(2, '0') + ':' + String(now.getMinutes()).padStart(2, '0');
    expect(line.textContent === clock, 'Beschriftung „' + line.textContent + '“, erwartet ' + clock);
    expect(cols.every((c, d) => d === today || !c.querySelector('.cal-now')), 'Linie auch an einem anderen Tag');
    return clock;
  });
  await step('admin nimmt spark3 aus dem Pool und wieder auf', async () => {
    const { w } = browser(admin, '#/status');
    await settle(w);
    const card = () => [...w.document.querySelectorAll('.card')].find((c) => c.querySelector('h2') && c.querySelector('h2').textContent === 'spark3');
    const button = (label) => [...card().querySelectorAll('button')].find((b) => b.textContent === label);
    button('Aus dem Pool nehmen').click();
    set(w, '#pool-reason', 'Rendertest-' + tag);
    await submit(w, '#pool-reason');
    expect(card().textContent.includes('nicht im Pool') && card().textContent.includes('Rendertest-' + tag), 'nicht herausgenommen: ' + card().textContent.slice(0, 200));
    button('Wieder aufnehmen').click();
    await settle(w);
    expect(card().textContent.includes('im Pool') && !card().textContent.includes('Rendertest-' + tag), 'nicht wieder aufgenommen');
  });
  await step('admin plant eine Wartung im Zeitplan', async () => {
    const { w } = browser(admin, '#/schedule');
    await settle(w);
    await click(w, 'Neuer Eintrag');
    check(w, 'input[name="s-kind"][value="maintenance"]');
    check(w, 'input[name="s-maint-node"][value="spark3"]');
    set(w, '#s-from', '2027-03-02T07:00');
    set(w, '#s-until', '2027-03-02T09:00');
    set(w, '#s-note', 'wartung-' + tag);
    await submit(w, '#s-note');
    const row = [...w.document.querySelectorAll('tbody tr')].find((tr) => tr.textContent.includes('wartung-' + tag));
    expect(row && row.textContent.includes('Wartung') && row.textContent.includes('spark3'), 'Eintrag fehlt: ' + ((w.document.querySelector('.overlay .notice') || {}).textContent));
    await click(w, 'Entfernen', 'wartung-' + tag);
  });
  await step('dozent teilt ein gemeinsames Kontingent mit Modellen, Wochentagen und Gültigkeit zu', async () => {
    const { w } = browser(dozent, '#/group/ki-praktikum');
    await settle(w);
    set(w, '#q-name', 'flow-gemeinsam-' + tag);
    set(w, '#q-requests_day', '50');
    check(w, 'input[name="q-shared"][value="shared"]');
    check(w, 'input[name="q-models"][value="some"]');
    check(w, 'input[name="q-model"][value="ollama/smollm2:135m"]');
    expect(w.document.querySelectorAll('#q-days [aria-pressed=true]').length === 7, 'nicht alle Tage vorausgewählt');
    for (const d of ['di', 'do', 'fr', 'sa', 'so']) w.document.querySelector('#q-days [data-day="' + d + '"]').click();
    set(w, '#q-time-start', '08:00');
    set(w, '#q-time-end', '18:00');
    set(w, '#q-valid-until', '2027-02-15');
    await submit(w, '#q-name');
    const t = text(w);
    expect(t.includes('flow-gemeinsam-' + tag + '“ angelegt'), 'nicht angelegt: ' + summary(w).errorsOnPage.join());
    expect(['für die Gruppe gemeinsam', 'Modelle: ollama/smollm2:135m', 'wöchentlich mo,mi 08:00-18:00', 'bis einschließlich 2027-02-15'].every((x) => t.includes(x)),
      'Angaben fehlen in: ' + (w.document.querySelector('.notice') || {}).textContent);
  });
  await step('Key-Auswahl zeigt nur nutzbare Kontingente (admin nicht das des Dozenten)', async () => {
    const a = browser(admin, '#/keys').w;
    await settle(a);
    const adminOptions = [...a.document.querySelectorAll('#key-kind option')].map((o) => o.textContent);
    expect(!adminOptions.some((t) => t.includes('ki-praktikum')), 'admin sieht fremdes Kontingent: ' + adminOptions.join(' | '));
    const st = browser(student, '#/keys').w;
    await settle(st);
    const studentOptions = [...st.document.querySelectorAll('#key-kind option')].map((o) => o.textContent);
    expect(studentOptions.some((t) => t.includes('ki-praktikum') && t.includes('von dozent')), 'student: ' + studentOptions.join(' | '));
  });
  await step('admin sucht unter Alle Keys und in den Benutzern', async () => {
    const { w } = browser(admin, '#/allkeys');
    await settle(w);
    const search = w.document.querySelector('input[type=search]');
    search.value = 'flow-' + tag;
    search.dispatchEvent(new w.Event('input'));
    const rows = w.document.querySelectorAll('tbody tr');
    expect(rows.length === 1 && rows[0].textContent.includes('student'), rows.length + ' Treffer');
    const u = browser(admin, '#/users').w;
    await settle(u);
    const s2 = u.document.querySelector('input[type=search]');
    s2.value = 'dozent';
    s2.dispatchEvent(new u.Event('input'));
    expect(u.document.querySelectorAll('tbody tr').length === 1, 'Suche nach dozent');
  });
  await step('Audit-Log mit deutschen Bezeichnungen', async () => {
    const { w } = browser(admin, '#/audit');
    await settle(w);
    const t = text(w);
    expect(t.includes('Key angelegt') && t.includes('Key »flow-' + tag + '«') && t.includes('Gruppe angelegt'), 'Bezeichnungen fehlen');
  });
  await step('Benutzer seitenweise, Suche beginnt wieder auf Seite 1', async () => {
    for (let i = 0; i < 105; i++) {
      await fetch(BASE + '/omega/api/users', { method: 'POST', headers: { Cookie: admin, 'Content-Type': 'application/json', 'X-Omega-CSRF': '1' }, body: JSON.stringify({ username: 'seite' + i + '-' + tag, role: 'user' }) });
    }
    const { w } = browser(admin, '#/users');
    await settle(w);
    expect(w.document.querySelectorAll('tbody tr').length === 50, w.document.querySelectorAll('tbody tr').length + ' Zeilen statt 50');
    const nav = w.document.querySelector('nav.pager');
    expect(!nav.hidden && nav.textContent.includes('Seite 1 von'), 'Leiste: ' + nav.textContent);
    await click(w, 'Weiter ›');
    expect(w.document.querySelector('nav.pager').textContent.includes('Seite 2 von'), 'nicht auf Seite 2');
    const search = w.document.querySelector('input[type=search]');
    search.value = 'seite1-' + tag;
    search.dispatchEvent(new w.Event('input'));
    expect(w.document.querySelectorAll('tbody tr').length === 1 && w.document.querySelector('nav.pager').hidden, 'Suche nicht auf Seite 1');
  });
  await step('Audit-Log: Suche beim Server, auch nach Bezeichnungen, und Blättern', async () => {
    const { w } = browser(admin, '#/audit');
    await settle(w);
    const search = w.document.querySelector('input[type=search]');
    search.value = 'Key angelegt';
    search.dispatchEvent(new w.Event('input'));
    await new Promise((r) => setTimeout(r, 300)); // die Suche wartet aufs Ende des Tippens
    await settle(w);
    const rows = [...w.document.querySelectorAll('tbody tr')];
    expect(rows.length && rows.every((tr) => tr.textContent.includes('Key angelegt')), rows.length + ' Treffer: ' + rows.map((tr) => tr.textContent).slice(0, 3).join(' | '));
    // Die Benutzer aus dem Schritt davor haben über 100 Einträge erzeugt
    search.value = '';
    search.dispatchEvent(new w.Event('input'));
    await new Promise((r) => setTimeout(r, 300)); // die Suche wartet aufs Ende des Tippens
    await settle(w);
    // Die letzte Leiste gehört zum Audit-Log, die erste zum Postausgang
    const auditNav = () => [...w.document.querySelectorAll('nav.pager')].pop();
    const nav = auditNav();
    expect(!nav.hidden, 'keine Blätterleiste');
    expect(nav.textContent.includes('Einträge 1–100'), 'Leiste: ' + nav.textContent);
    const first = w.document.querySelector('tbody tr').textContent;
    [...nav.querySelectorAll('button')].find((b) => b.textContent.includes('Weiter')).click();
    await settle(w);
    const nav2 = auditNav();
    expect(nav2.textContent.includes('Einträge 101–'), 'Leiste nach Weiter: ' + nav2.textContent);
    expect(w.document.querySelector('tbody tr').textContent !== first, 'gleiche Seite nach Weiter');
  });
  await step('admin löscht alte Metadaten (älter als 3650 Tage, also nichts)', async () => {
    const { w } = browser(admin, '#/audit');
    await settle(w);
    w.confirm = () => true;
    set(w, '#prune-days', '3650');
    await submit(w, '#prune-days');
    expect(text(w).includes('0 Einträge gelöscht'), 'keine Rückmeldung: ' + summary(w).errorsOnPage.join());
  });
  await step('student erstellt auf Konto & Sicherheit eine Auskunft über sich selbst', async () => {
    const { w } = browser(student, '#/account');
    await settle(w);
    const link = [...w.document.querySelectorAll('a.btn')].find((a) => a.textContent === 'Auskunft erstellen');
    expect(link && link.getAttribute('href') === '/omega/api/me/gdpr/report' && link.target === '_blank', 'Knopf fehlt');
    const res = await fetch(BASE + link.getAttribute('href'), { headers: { Cookie: student } });
    const html = await res.text();
    expect(res.status === 200 && html.includes('betrifft <b>student</b>') && !/\bdozent\b/.test(html), 'Bericht: ' + res.status);
  });
  await step('DSGVO: Auskunft öffnet den Bericht, Löschung mit zwei Rückfragen', async () => {
    const { w } = browser(admin, '#/users');
    await settle(w);
    set(w, '#u-name', 'dsgvo-' + tag);
    await submit(w, '#u-name');
    w.location.hash = '#/gdpr';
    await settle(w);
    // Auskunft: der Link auf den Bericht wird geöffnet
    let opened = null;
    w.HTMLAnchorElement.prototype.click = function () { opened = this.getAttribute('href'); };
    set(w, '#gdpr-report-user', 'student');
    await submit(w, '#gdpr-report-user');
    expect(opened === '/omega/api/gdpr/student/report', 'Bericht nicht geöffnet: ' + opened);
    const res = await fetch(BASE + opened, { headers: { Cookie: admin } });
    const html = await res.text();
    expect(res.status === 200 && html.includes('Datenauskunft nach Art. 15 DSGVO') && !/\bdozent\b/.test(html), 'Bericht: ' + res.status);
    expect((res.headers.get('content-security-policy') || '').includes("default-src 'none'"), 'Bericht ohne strenge CSP');
    // Administratoren lassen sich nicht löschen
    set(w, '#gdpr-delete-user', 'admin');
    await submit(w, '#gdpr-delete-user');
    expect(text(w).includes('Administratoren können nicht gelöscht werden') && !w.document.querySelector('.overlay'), 'admin nicht abgewiesen');
    // Erste Rückfrage: Ja oder Nein
    set(w, '#gdpr-delete-user', 'dsgvo-' + tag);
    await submit(w, '#gdpr-delete-user');
    const overlay = () => w.document.querySelector('.overlay');
    expect(overlay() && overlay().textContent.includes('nicht rückgängig'), 'erste Rückfrage fehlt');
    const btn = (label) => [...overlay().querySelectorAll('button')].find((b) => b.textContent === label);
    btn('Ja, löschen').click();
    // Zweite Rückfrage: Wort eintippen
    const confirmInput = $(w, '#gdpr-confirm');
    expect(confirmInput, 'zweite Rückfrage fehlt');
    const typeWord = (v) => { confirmInput.value = v; confirmInput.dispatchEvent(new w.Event('input')); };
    typeWord('LÖSCH');
    expect(btn('Endgültig löschen').disabled, 'Knopf trotz falschem Wort aktiv');
    typeWord('LÖSCHEN');
    expect(!btn('Endgültig löschen').disabled, 'Knopf trotz richtigem Wort inaktiv');
    await submit(w, '#gdpr-confirm');
    expect(!overlay() && text(w).includes('Daten von dsgvo-' + tag + ' gelöscht'), 'nicht gelöscht: ' + summary(w).errorsOnPage.join());
    const users = await (await fetch(BASE + '/omega/api/users', { headers: { Cookie: admin } })).json();
    expect(!users.some((u) => u.username === 'dsgvo-' + tag), 'Benutzer noch da');
  });
  await step('admin legt einen Benutzer an und sperrt ihn', async () => {
    const { w } = browser(admin, '#/users');
    await settle(w);
    set(w, '#u-name', 'flow' + tag);
    set(w, '#u-pw', '1234');
    await submit(w, '#u-name');
    await click(w, 'Sperren', 'flow' + tag);
    const row = [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes('flow' + tag));
    expect(row && row.textContent.includes('gesperrt'), 'nicht gesperrt: ' + (row && row.textContent));
  });

  // Uncensored: am Ende, und alles wird zurückgenommen, damit die Abläufe davor unberührt bleiben.
  // demo.sh hat schon vllm/smollm2-360m markiert und student ein uncensored Kontingent gegeben;
  // student darf uncensored Modelle deshalb sehen.
  const UNC = 'ollama/smollm2:135m';
  const DEMO_UNC = 'vllm/smollm2-360m';
  const toggle = async (w, label, on) => {
    const box = $(w, `input[aria-label="${label}"]`);
    if (!box) throw new Error('Schalter fehlt: ' + label);
    if (box.checked === on) return;
    box.checked = on;
    box.dispatchEvent(new w.Event('change', { bubbles: true }));
    await settle(w);
  };
  await step('admin markiert ein Modell als uncensored und erlaubt dozent uncensored Kontingente', async () => {
    const { w } = browser(admin, '#/uncensored');
    await settle(w);
    await toggle(w, UNC + ' uncensored', true);
    const row = [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes('smollm2:135m'));
    expect(row && row.querySelector('.chip.uncensored'), 'kein Label am markierten Modell');
    await toggle(w, 'dozent darf uncensored', true);
    expect($(w, 'input[aria-label="dozent darf uncensored"]').checked, 'Erlaubnis nicht gesetzt');
  });
  await step('ein User ohne uncensored Kontingent sieht das uncensored Modell nicht', async () => {
    const { w: aw } = browser(admin, '#/users');
    await settle(aw);
    set(aw, '#u-name', 'plain' + tag);
    set(aw, '#u-pw', '1234');
    await submit(aw, '#u-name');
    const { w } = browser(await login('plain' + tag), '#/keys');
    await settle(w);
    expect(!text(w).includes('smollm2:135m'), 'plain' + tag + ' sieht smollm2:135m');
  });
  await step('dozent wählt im Kontingent „Uncensored“: Hinweis, Grund und nur uncensored Modelle', async () => {
    const { w } = browser(dozent, '#/groups');
    await settle(w);
    const unc = $(w, 'input[name="q-kind"][value="uncensored"]');
    expect(unc, 'keine Auswahl der Art');
    check(w, 'input[name="q-kind"][value="uncensored"]');
    expect(!$(w, '#q-purpose').closest('[hidden]'), 'Grund nicht sichtbar');
    expect(text(w).includes('dienstliche Zwecke'), 'Hinweis fehlt');
    const models = [...w.document.querySelectorAll('input[name="q-model"]')].map((i) => i.value);
    expect(models.includes(UNC) && models.every((m) => m === UNC || m === DEMO_UNC),
      'Modellauswahl: ' + models.join(', '));
  });
  await step('admin legt sich über den Dialog einen uncensored Key an', async () => {
    const { w } = browser(admin, '#/keys');
    await settle(w);
    set(w, '#key-name', 'unc-' + tag);
    set(w, '#key-kind', 'uncensored-none');
    await submit(w, '#key-name');
    expect($(w, '.dialog .notice.uncensored'), 'kein Hinweis im Dialog');
    set(w, '#unc-purpose', 'Red Team im abgesprochenen Penetrationstest');
    $(w, '#unc-agree').checked = true;
    await submit(w, '#unc-purpose');
    expect($(w, '.secret code'), 'Key wird nicht angezeigt: ' + summary(w).errorsOnPage.join());
    const row = [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes('unc-' + tag));
    expect(row && row.querySelector('.chip.uncensored'), 'kein Label am Key');
  });
  await step('admin legt im Modellkatalog Modalitäten und Zweck fest, student sieht sie unter Endpunkte', async () => {
    const { w } = browser(admin, '#/catalog');
    await settle(w);
    const row = () => [...w.document.querySelectorAll('tbody tr')].find((tr) => tr.textContent.includes('smollm2:135m'));
    expect(row() && row().textContent.includes('erkannt'), 'smollm2:135m nicht erkannt: ' + (row() || {}).textContent);
    await click(w, 'Bearbeiten', 'smollm2:135m');
    expect($(w, '.overlay .dialog'), 'Bearbeiten öffnet kein Overlay');
    expect($(w, '.dialog .tog[data-mod="text"] .det'), 'Text ist nicht als erkannt markiert');
    $(w, '.dialog .tog[data-mod="image"]').dispatchEvent(new w.MouseEvent('click', { bubbles: true }));
    expect($(w, '#catalog-purpose-de') && $(w, '#catalog-purpose-en'), 'nicht je Sprache ein Feld für den Zweck');
    set(w, '#catalog-purpose-de', 'Kleines Testmodell ' + tag);
    set(w, '#catalog-purpose-en', 'Small test model ' + tag);
    await click(w, 'Speichern');
    expect(!$(w, '.overlay'), 'Overlay bleibt offen: ' + ($(w, '.dialog .notice.error') || {}).textContent);
    expect(text(w).includes('smollm2:135m gespeichert'), 'nicht gespeichert: ' + summary(w).errorsOnPage.join());
    expect(row().textContent.includes('Kleines Testmodell ' + tag) && row().textContent.includes('von Hand'), 'Zeile: ' + row().textContent);
    const st = browser(student, '#/keys').w;
    await settle(st);
    const item = () => [...st.document.querySelectorAll('.model-list li')].find((li) => li.textContent.includes('ollama/smollm2:135m'));
    expect(item() && item().querySelector('.purpose').textContent === 'Kleines Testmodell ' + tag, 'kein Zweck unter Endpunkte');
    expect(item().querySelector('.mio').textContent.includes('Eingabe: Text, Bild; Ausgabe: Text'), 'Modalitäten: ' + item().querySelector('.mio').textContent);
    const images = [...st.document.querySelectorAll('.fchip')].find((b) => b.textContent === 'Verstehen Bilder');
    expect(images, 'kein Filter für Bilder');
    images.dispatchEvent(new st.MouseEvent('click', { bubbles: true }));
    const shown = [...st.document.querySelector('.model-list').children];
    expect(shown.length >= 1 && shown.every((li) => li.querySelector('.mio').textContent.includes('Bild')), shown.length + ' Modelle nach Filter');
    // Zurück auf die Erkennung, damit der Test wiederholbar bleibt
    await click(w, 'Bearbeiten', 'smollm2:135m');
    expect($(w, '#catalog-purpose-en').value === 'Small test model ' + tag, 'englischer Zweck nicht gespeichert');
    await click(w, 'Auf Erkennung zurücksetzen');
    expect(row().textContent.includes('erkannt') && !row().textContent.includes('von Hand'), 'nicht zurückgesetzt: ' + row().textContent);
  });
  await step('admin nimmt Markierung und Erlaubnis zurück', async () => {
    const { w } = browser(admin, '#/uncensored');
    await settle(w);
    w.confirm = () => true;
    await toggle(w, 'dozent darf uncensored', false);
    await toggle(w, UNC + ' uncensored', false);
    const row = [...w.document.querySelectorAll('tr')].find((tr) => tr.textContent.includes('smollm2:135m'));
    expect(row && !row.querySelector('.chip.uncensored'), 'noch ein Label an smollm2:135m');
  });
}

main().catch((e) => { console.error(e); process.exit(1); });
