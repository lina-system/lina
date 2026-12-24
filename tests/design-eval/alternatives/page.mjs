// Draws every version side by side and sends one pull to all of them. Reloading the page forgets everything.
import { session } from './session.mjs';

const byId = (id) => document.getElementById(id);
const study = await (await fetch('seed-drawer.study.json')).json();
byId('question').textContent = study.question;
byId('success').textContent = study.success;

const original = { id: 'original', approach: 'As it is now.', dir: study.original };
const views = {
  alternatives: [original, ...study.alternatives],
  finished: [original, { id: 'finished', approach: 'The chosen drawer with the rest of the feature.', dir: study.finished }],
};
const LABEL_PX = 40;
const depth = study.action.start.labels.length * LABEL_PX;

let trial;
let cards;
let input = [];
// Time runs only while something can move, so a replay has no idle stretches.
let clock = 0;
let quiet = Infinity;
let playing;

function element(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
}

function controlsOf(card, controls = {}) {
  const rows = Object.entries(controls).map(([name, { says, min, max, step }]) => {
    const value = element('output');
    const slider = element('input', { type: 'range', min, max, step });
    slider.addEventListener('input', () => {
      trial.tune(card.id, name, Number(slider.value));
      changed();
    });
    return { name, value, slider, row: element('label', {}, `${says}: `, value, slider) };
  });
  const reset = element('button', { textContent: 'Reset' });
  reset.addEventListener('click', () => {
    trial.reset(card.id);
    changed();
  });
  function changed() {
    stopPlaying();
    show();
    draw();
  }
  function show() {
    for (const { name, value, slider } of rows) value.value = slider.value = trial.values(card.id)[name];
  }
  show();
  return rows.length ? [...rows.map(({ row }) => row), reset] : [];
}

function draw(until = Infinity) {
  for (const { id, front, path } of cards) {
    if (!path) continue;
    const trace = trial.trace(id);
    const end = Math.max(1, trace.at(-1).t);
    front.style.height = `${trace.findLast(({ t }) => t <= until).state.open}px`;
    path.setAttribute('points', trace.map(({ t, state }) => `${(100 * t) / end},${(48 * state.open) / depth}`).join(' '));
  }
}

function stopPlaying() {
  playing = undefined;
}

function play() {
  playing = { from: performance.now(), until: input.at(-1)?.t ?? 0 };
}

function load(events) {
  stopPlaying();
  input = [...events];
  clock = input.at(-1)?.t ?? 0;
  quiet = Infinity;
  trial.load(input);
  draw();
}

function send(event) {
  input.push(event);
  trial.send(event);
}

async function open(view) {
  const versions = await Promise.all(views[view].map(async (version) => ({ ...version, ...(version.picture ? {} : await import(`./${version.dir}/artifact.mjs`)) })));
  trial = session(versions.filter(({ picture }) => !picture), study.action.start);
  cards = versions.map(({ id, approach, controls, dir, picture }) => {
    if (picture) {
      const image = element('img', { src: `${dir}/${picture}`, alt: approach });
      return { id, node: element('article', {}, element('h2', { textContent: id }), element('p', { textContent: approach }), image) };
    }
    const front = element('div', { className: 'front' }, ...study.action.start.labels.map((text) => element('div', { className: 'label', textContent: text })));
    const chart = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    chart.setAttribute('viewBox', '0 0 100 48');
    chart.setAttribute('preserveAspectRatio', 'none');
    chart.setAttribute('role', 'img');
    chart.setAttribute('aria-label', 'How far it was open over time');
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'polyline');
    chart.append(path);
    const node = element('article', {}, element('h2', { textContent: id }), element('p', { textContent: approach }),
      element('div', { className: 'drawer' }, front), chart);
    node.append(...controlsOf({ id }, controls));
    return { id, front, path, node };
  });
  byId('cards').replaceChildren(...cards.map(({ node }) => node));
  load(input);
}

const hand = byId('hand');
let lastY;
hand.addEventListener('pointerdown', (event) => {
  stopPlaying();
  hand.setPointerCapture(event.pointerId);
  hand.classList.add('held');
  lastY = event.clientY;
  quiet = 0;
  send({ type: 'down', t: clock });
  draw();
});
hand.addEventListener('pointermove', (event) => {
  if (lastY === undefined) return;
  send({ type: 'move', t: clock, dy: event.clientY - lastY });
  lastY = event.clientY;
  draw();
});
hand.addEventListener('lostpointercapture', () => {
  hand.classList.remove('held');
  lastY = undefined;
  send({ type: 'up', t: clock });
  draw();
});

byId('view').addEventListener('change', ({ target }) => open(target.value));
byId('example').addEventListener('click', () => {
  load(study.action.events);
  play();
});
byId('replay').addEventListener('click', () => {
  load(input);
  play();
});
byId('restart').addEventListener('click', () => load([]));

await open('alternatives');
let before = performance.now();
requestAnimationFrame(function frame(now) {
  const passed = Math.min(50, Math.max(0, now - before));
  before = now;
  if (playing) {
    const at = now - playing.from;
    draw(Math.max(0, at));
    if (at >= playing.until) stopPlaying();
  } else if (lastY !== undefined || quiet < 1000) {
    quiet = lastY === undefined ? quiet + passed : 0;
    clock += passed;
    send({ type: 'frame', t: clock });
    draw();
  }
  requestAnimationFrame(frame);
});
