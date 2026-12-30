'use strict';

// The key is the part of the address after '#'. It never travels in a request line.
const key = new URLSearchParams(location.hash.slice(1)).get('k') || '';
const POLL_MS = 200;
const HOLD_MS = 150;
const PULSE_MS = 500;

const $ = id => document.getElementById(id);
let state = null;
let shape = '';
let cards = [];
let holding = null;
let holdTimer = null;
let pollTimer = null;
let failures = 0;
let factsText = '';
let axesShape = '';
let bars = [];
let pitchChips = new Map();

/** A new element. Text is always set as text, never as markup: names come from devices. */
function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
}

async function call(method, path, body) {
  const reply = await fetch(path, { method, body, cache: 'no-store', headers: { 'X-Pad-Haptics-Key': key } });
  if (!reply.ok) {
    const problem = new Error((await reply.text()) || String(reply.status));
    problem.status = reply.status;
    throw problem;
  }
  return reply.json();
}

function poll() {
  return call('GET', '/state').then(show, offline);
}

/** Ask for something. `n` orders the requests, so a late one cannot undo a newer one. */
function act(body) {
  return call('POST', '/do', body + '&n=' + Date.now()).then(show, offline);
}

function offline(problem) {
  failures += 1;
  if (problem.status === 403) {
    lost('This page needs the address that `pad-haptics ui` printed: it carries the key.');
  } else if (failures >= 3) {
    lost('The motor test does not answer any more. Start `pad-haptics ui` again and use the new address.');
  }
}

function lost(text) {
  stopHold(true);
  $('main').hidden = true;
  $('hint').hidden = false;
  $('hint').textContent = text;
  $('pad').textContent = 'Not connected';
  shape = '';
}

/** Slider values of the given actuators, zero for the others. */
function levels(only) {
  return cards.map((c, i) => (only == null || only.includes(i) ? Number(c.slider.value) : 0)).join(',');
}

function firstGroup() {
  const group = cards.length ? cards[0].a.group : null;
  return cards.map((c, i) => (c.a.group === group ? i : -1)).filter(i => i >= 0);
}

function startHold(indexes, button) {
  stopHold(true);
  holding = { indexes, button };
  button.classList.add('down');
  const send = () => act('op=hold&l=' + levels(holding.indexes));
  send();
  holdTimer = setInterval(send, HOLD_MS);
}

function stopHold(quiet) {
  if (!holding) return;
  clearInterval(holdTimer);
  holdTimer = null;
  holding.button.classList.remove('down');
  holding = null;
  if (quiet !== true) act('op=stop');
}

function stopAll() {
  stopHold(true);
  act('op=stop');
}

/** Toggle one place in what was felt for actuator `i`. "Nothing" excludes the places. */
function feel(i, place) {
  const id = cards[i].a.id;
  const now = new Set(((state && state.felt[id]) || '').split(',').filter(Boolean));
  if (place === 'nothing') {
    const was = now.has('nothing');
    now.clear();
    if (!was) now.add('nothing');
  } else {
    now.delete('nothing');
    if (now.has(place)) now.delete(place);
    else now.add(place);
  }
  act('op=felt&a=' + id + '&v=' + ([...now].join(',') || 'unset'));
}

function card(a, i, places) {
  const box = el('div', 'card place-' + a.place);
  const head = el('div', 'head');
  const name = el('span', 'name', a.label);
  if (a.coil) name.append(' ', el('span', 'tag', 'coil'));
  head.append(name, el('kbd', '', String(i + 1)));

  const slider = el('input');
  slider.type = 'range';
  slider.min = '10';
  slider.max = '100';
  slider.step = '5';
  slider.value = '80';
  slider.setAttribute('aria-label', a.label + ' strength in percent');
  const shown = el('output', '', '80 %');
  slider.addEventListener('input', () => {
    shown.textContent = slider.value + ' %';
  });
  const strength = el('div', 'row');
  strength.append(slider, shown);

  const pulse = el('button', '', 'Pulse');
  pulse.type = 'button';
  pulse.addEventListener('click', () => act('op=pulse&ms=' + PULSE_MS + '&l=' + levels([i])));

  const hold = el('button', '', 'Hold');
  hold.type = 'button';
  hold.addEventListener('pointerdown', e => {
    hold.setPointerCapture(e.pointerId);
    startHold([i], hold);
  });
  for (const name of ['pointerup', 'pointercancel', 'lostpointercapture', 'blur']) {
    hold.addEventListener(name, stopHold);
  }
  hold.addEventListener('keydown', e => {
    if ((e.key === ' ' || e.key === 'Enter') && !e.repeat) {
      e.preventDefault();
      startHold([i], hold);
    }
  });
  hold.addEventListener('keyup', e => {
    if (e.key === ' ' || e.key === 'Enter') {
      e.preventDefault();
      stopHold();
    }
  });
  const buttons = el('div', 'row');
  buttons.append(pulse, hold);

  const felt = el('div', 'felt');
  felt.append(el('span', 'ask', 'Felt in'));
  const chips = new Map();
  for (const [id, label] of [...places, ['nothing', 'Nothing']]) {
    const chip = el('button', 'chip', label);
    chip.type = 'button';
    chip.setAttribute('aria-pressed', 'false');
    chip.addEventListener('click', () => feel(i, id));
    chips.set(id, chip);
    felt.append(chip);
  }

  box.append(head, strength, buttons, felt);
  cards[i] = { a, box, slider, chips };
  return box;
}

/** The pitches a coil's tone can have. Shown only for a controller that has coils. */
function buildPitches(rig, pitches) {
  pitchChips = new Map();
  const chips = [];
  for (const hz of pitches || []) {
    const chip = el('button', 'chip', hz + ' Hz');
    chip.type = 'button';
    chip.setAttribute('aria-pressed', 'false');
    chip.addEventListener('click', () => act('op=pitch&hz=' + hz));
    pitchChips.set(hz, chip);
    chips.push(chip);
  }
  $('pitches').replaceChildren(...chips);
  $('tone').hidden = !rig.actuators.some(a => a.coil);
}

function build(rig, places) {
  cards = [];
  const groups = new Map();
  rig.actuators.forEach((a, i) => {
    if (!groups.has(a.group)) groups.set(a.group, []);
    groups.get(a.group).push(card(a, i, places));
  });
  const all = [];
  for (const [name, boxes] of groups) {
    const grid = el('div', 'grid');
    grid.append(...boxes);
    all.push(el('h2', '', name), grid);
  }
  $('groups').replaceChildren(...all);
}

function showFacts(facts) {
  const text = JSON.stringify(facts);
  if (text === factsText) return;
  factsText = text;
  const rows = [];
  for (const [name, value] of facts) rows.push(el('dt', '', name), el('dd', '', value));
  $('facts').replaceChildren(...rows);
}

function showSensors(sensors) {
  const names = sensors ? sensors.axes.map(a => a[0]).join(',') : '';
  if (names !== axesShape) {
    axesShape = names;
    bars = [];
    const rows = [];
    for (const [name] of sensors ? sensors.axes : []) {
      const track = el('div', 'track');
      const fill = el('div', 'fill');
      track.append(fill);
      const num = el('span', 'num', '');
      bars.push({ fill, num });
      rows.push(el('span', '', name), track, num);
    }
    $('sensors').replaceChildren(...rows);
  }
  if (!sensors) {
    $('buttons').textContent = 'This way of reaching the controller does not show its sensors.';
    return;
  }
  sensors.axes.forEach(([, value], i) => {
    bars[i].fill.style.width = (value / 255) * 100 + '%';
    bars[i].num.textContent = String(value);
  });
  $('buttons').textContent = 'Pressed: ' + (sensors.buttons.length ? sensors.buttons.join(' ') : 'nothing');
}

function show(s) {
  state = s;
  failures = 0;
  $('message').textContent = s.message || '';
  $('journal').textContent = s.journal ? 'Record of this session: ' + s.journal : '';
  $('limit').textContent = String(s.max_run_ms / 1000);
  const rig = s.rig;
  $('main').hidden = !rig;
  $('hint').hidden = Boolean(rig);
  if (!rig) {
    stopHold(true);
    $('pad').textContent = 'No controller';
    $('hint').textContent = s.hint || 'Looking for a controller.';
    shape = '';
    return;
  }
  $('pad').textContent = rig.title;
  const now = rig.title + '|' + rig.actuators.map(a => a.id).join(',');
  if (now !== shape) {
    shape = now;
    build(rig, s.places);
    buildPitches(rig, s.pitches);
  }
  for (const [hz, chip] of pitchChips) chip.setAttribute('aria-pressed', hz === s.pitch ? 'true' : 'false');
  cards.forEach((c, i) => {
    c.box.classList.toggle('on', s.levels[i] > 0);
    const felt = new Set((s.felt[c.a.id] || '').split(',').filter(Boolean));
    for (const [id, chip] of c.chips) chip.setAttribute('aria-pressed', felt.has(id) ? 'true' : 'false');
  });
  $('doing').textContent = s.tripped ? 'Let go, then press again.' : s.doing === 'count' ? s.step : '';
  showFacts(rig.facts);
  showSensors(rig.sensors);
}

/** Ask for the state only while somebody can see the page. */
function schedule() {
  clearInterval(pollTimer);
  pollTimer = null;
  if (document.hidden) {
    stopHold();
    return;
  }
  poll();
  pollTimer = setInterval(poll, POLL_MS);
}

$('stop').addEventListener('click', stopAll);
$('count').addEventListener('click', () => act('op=count&l=' + levels()));
$('all').addEventListener('click', () => act('op=pulse&ms=' + PULSE_MS + '&l=' + levels(firstGroup())));

document.addEventListener('keydown', e => {
  if (e.key === 'Escape') {
    stopAll();
    return;
  }
  if (e.ctrlKey || e.metaKey || e.altKey || e.repeat || e.target instanceof HTMLInputElement) return;
  const n = Number(e.key);
  if (Number.isInteger(n) && n >= 1 && n <= cards.length) {
    act('op=pulse&ms=' + PULSE_MS + '&l=' + levels([n - 1]));
  }
});

document.addEventListener('visibilitychange', schedule);
window.addEventListener('pagehide', () => {
  stopHold(true);
  // The page is going away; `keepalive` lets this one request outlive it.
  fetch('/do', {
    method: 'POST',
    body: 'op=stop&n=' + Date.now(),
    keepalive: true,
    headers: { 'X-Pad-Haptics-Key': key },
  }).catch(() => {});
});

if (key) schedule();
else lost('This page needs the address that `pad-haptics ui` printed: it carries the key.');
