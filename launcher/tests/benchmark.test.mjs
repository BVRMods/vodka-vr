import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, modules } from './launcher-source.mjs'

function load(file, bindings, result) {
  const source = modules.find(module => module.fileName === file).statements
    .filter(node => !ts.isImportDeclaration(node))
    .map(node => node.getText().replace(/^export /, '')).join('\n')
  return runInNewContext(launcherScript(source + '\n;' + result), bindings)
}

function fixture() {
  const calls = []
  const idle = { active: false, downloading: false, virageInstalled: false, virageVersion: '0.7.2', runs: [] }
  const api = load('pages/benchmark.ts', {
    esc: String, t: String, tx: String, formatChoiceLabel: String, getLanguage: () => 'en',
    isBusyProcess: () => false, shadersReady: () => true, icons: {}, virageIcon: '',
    config: { paths: { gameDir: 'game', larpExe: 'core', dataDir: 'data' }, launch: {} },
    values: {}, confirmAction: async () => true,
    openBenchmarkRun: async id => calls.push(['open', id]),
    deleteBenchmarkRun: async id => calls.push(['delete', id]),
    benchmarkHistory: async () => idle,
  }, '({ page, renderBenchmark, renderDetail, manageRun })')
  api.page.history = { ...idle }
  return { ...api, calls }
}

test('Benchmark explains the initial download and distinguishes it from running and stopping', () => {
  const { page, renderBenchmark } = fixture()
  assert.match(renderBenchmark(), /First run downloads VIrage/)
  Object.assign(page.history, { active: true, downloading: true })
  assert.match(renderBenchmark(), /Downloading VIrage…/)
  assert.doesNotMatch(renderBenchmark(), /First run downloads/)
  Object.assign(page.history, { downloading: false, virageInstalled: true })
  assert.match(renderBenchmark(), /Running…/)
  page.stopping = true
  assert.match(renderBenchmark(), /Stopping…/)
})

test('Details show pacing, open the selected folder and drop deleted runs from comparisons', async () => {
  const { page, renderDetail, manageRun, calls } = fixture()
  const run = { id: 'run-1', started: 1, passes: [], track: 'atlantic', variant: 0, settings: { vsync: 'on', frame_pacing: 'off' } }
  page.history.runs = [run]
  page.detail = run.id
  page.selected = [run.id, 'run-2']
  assert.match(renderDetail(run), /VSync<\/dt><dd>on/)
  assert.match(renderDetail(run), /Smooth frame pacing<\/dt><dd>off/)
  page.history.active = true
  assert.match(renderDetail(run), /data-bench-delete="run-1" disabled/)
  await manageRun(run.id, false)
  await manageRun(run.id, true)
  assert.deepEqual(calls, [['open', 'run-1']])
  page.history.active = false
  await manageRun(run.id, true)
  assert.deepEqual(calls.at(-1), ['delete', 'run-1'])
  assert.equal(page.detail, '')
  assert.deepEqual([...page.selected], ['run-2'])
  assert.equal(page.history.runs.length, 0)
})

test('PNG report uses its translated heading and finite chart coordinates for invalid frame times', async () => {
  const labels = []
  const ctx = new Proxy({
    fillText: label => labels.push(label),
    roundRect: (...args) => assert.ok(args.slice(0, 4).every(Number.isFinite)),
    measureText: () => ({ width: 10 }),
  }, { get: (target, key) => target[key] ?? (() => {}) })
  const canvas = { getContext: () => ctx, toBlob: done => done({}) }
  const { renderReport, fpsAt } = load('pages/benchmark/report.ts', {
    Image: class { async decode() {} }, virageIcon: '',
    Path2D: class { addPath() {} }, document: { createElement: () => canvas },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
  }, '({ renderReport, fpsAt })')
  for (const ms of [0, -1, Infinity, NaN, Number.MIN_VALUE]) assert.equal(fpsAt(ms), 0)
  assert.equal(fpsAt(20), 50)
  await renderReport([{ summary: { fps_mean: 60, frametime_p95_ms: 0, frametime_p99_ms: -1 } }], {
    title: 'Rapport', credit: 'Avec VIrage', track: 'Atlantic', name: () => 'A', number: String, settings: () => [],
    metrics: ['FPS', 'p95', 'p99'],
  })
  assert.ok(labels.includes('Rapport · Atlantic'))
  assert.ok(labels.some(label => label.startsWith('Avec VIrage')))
})
