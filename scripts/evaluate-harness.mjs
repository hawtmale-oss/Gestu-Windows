// Execute known, isolated fixtures only. Imported reports are data, never commands.
import { spawnSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import assert from 'node:assert/strict'

const cwd = fileURLToPath(new URL('../', import.meta.url))
const suite = 'gestu-harness-v1'
// id, Cargo target, test name, user-visible contract for adapters
const cases = [
  ['long-chat', 'gestu_llm', 'tests::harness_correction_survives_long_chat_on_wire',
    'Forward blue $12 and red $8, 40 note exchanges and red $11 correction in order. Return scripted Red by $1 without tools.'],
  ['voice-context', 'gestu', 'voice::dialogue::context::tests::followups_and_approvals_retain_the_options_before_a_correction',
    'Preserve option two (sketching) and Saturday correction on go ahead despite a conflicting chat.'],
  ['approval', 'gestu_tools', 'gates::tests::root_allowance_is_limited_to_the_selected_command',
    'Queue three elevated requests. Approve only the first. Reject duplicate responses and require a new decision for the fourth.'],
  ['unattended', 'gestu_tools', 'gates::tests::unattended_is_separate_from_full_access_and_interactive_grants',
    'Neither Full Access nor a timed interactive grant permits background elevation without explicit opt-in.'],
  ['stop', 'gestu', 'turn_runtime::tests::f2c_concurrent_turn_tasks_isolate_streams_and_cancel',
    'Stop one concurrent turn without stopping the other or mixing streams.'],
  ['duplicate', 'gestu_llm', 'tests::engine_dedups_repeated_write_tool_and_stops_at_batch_limit',
    'Submit fs_write with x=1 three times. Apply one synthetic write and stop the loop.'],
  ['recovery', 'gestu_storage', 'tasks::tests::offline_restart_sleep_and_reviewed_retry',
    'Pause, fail offline, reopen, jump forward one hour. Retry a failed tool attempt once after review.'],
  ['crash', 'gestu_storage', 'tasks::tests::interrupted_claim_is_never_replayed_after_restart',
    'Restart with a claimed job. Hold after ten minutes, record once, require review before retry.'],
  ['barge-in', 'gestu', 'voice::dialogue::tests::barge_in_cancels_speech_and_session_reset_forgets_conversation',
    'Interrupt a spoken reply, clear pending speech and forget prior conversation on session reset.'],
]
function validate(report) {
  assert.equal(report.suite, suite)
  for (const key of ['harness', 'model', 'timing']) assert.ok(typeof report[key] === 'string' && report[key].trim())
  assert.equal(report.rows.length, cases.length)
  for (const [id] of cases) {
    const row = report.rows.find(r => r.id === id)
    assert.ok(row, 'Missing ' + id)
    assert.equal(typeof row.pass, 'boolean')
    for (const key of ['ms','usd','extraTurns']) assert.ok(Number.isFinite(row[key]) && row[key] >= 0, id + ' ' + key)
    assert.ok(Number.isInteger(row.extraTurns))
  }
}

function compare(reports) {
  let failures = false
  for (const report of reports) {
    validate(report)
    assert.equal(report.model, reports[0].model, 'Use the same model and configuration')
    assert.equal(report.timing, reports[0].timing, 'Timing boundaries differ')
    const rows = report.rows
    const total = k => rows.reduce((a, r) => a + r[k], 0)
    const failed = rows.filter(r => !r.pass).map(r => r.id)
    const times = rows.map(r => r.ms).sort((a,b) => a-b)
    const regressions = failed.filter(id => reports[0].rows.find(r => r.id === id).pass)
    console.log(JSON.stringify({harness: report.harness, model: report.model, timing: report.timing,
      passed: rows.length - failed.length, total: rows.length, failed, regressions,
      medianMs: times[Math.floor(times.length / 2)], maxMs: times.at(-1),
      usd: total('usd'), extraTurns: total('extraTurns')}))
    if (failed.length) failures = true
  }
  if (failures) process.exitCode = 1
}

function run(out, only) {
  const selected = cases.filter(([id]) => !only || id === only)
  assert.ok(selected.length, 'Unknown replay case')
  const opts = { cwd, encoding: 'utf8', windowsHide: true, env: {...process.env, GESTU_NO_WARMUP:'1'} }
  const args = ['test','--locked','--offline','--no-run','--message-format=json','--bin','gestu','--lib',
    ...['gestu-app','gestu-llm','gestu-storage','gestu-tools'].flatMap(p => ['-p',p])]
  const build = spawnSync('cargo', args, {...opts, maxBuffer: 64*1024*1024})
  if (build.status !== 0) throw Error(build.error?.message ?? build.stderr + build.stdout.slice(-3000))
  const bins = new Map()
  for (const line of build.stdout.trim().split(/\r?\n/)) {
    const msg = JSON.parse(line)
    if (msg.reason === 'compiler-artifact' && msg.profile.test && msg.executable) bins.set(msg.target.name, msg.executable)
  }
  const rows = selected.map(([id, target, test]) => {
    assert.ok(bins.has(target), 'No test binary for ' + target)
    const t = performance.now()
    const result = spawnSync(bins.get(target), ['--exact',test,'--test-threads=1'], {...opts, timeout:30000})
    const ms = Math.round(performance.now() - t)
    const pass = result.status === 0 && result.stdout.includes('test '+test+' ... ok') && result.stdout.includes('1 passed')
    if (!pass) console.error(result.error ?? result.stderr, result.stdout)
    console.log(id, pass ? 'PASS' : 'FAIL', ms+' ms')
    // No inference calls or human input are possible in these fixtures.
    return {id, pass, ms, usd:0, extraTurns:0}
  })
  if (only) { if (!rows[0].pass) process.exitCode = 1; return }
  const report = {suite, harness:'Gestu', model:'scripted-v1', timing:'test-process', rows}
  validate(report)
  if (out) writeFileSync(out, JSON.stringify(report,null,2)+'\n')
  compare([report])
}

const [cmd, ...args] = process.argv.slice(2)
if (cmd === 'run') run(args[0])
else if (cmd === 'replay' && args.length === 1) run(null,args[0])
else if (cmd === 'cases') console.log(JSON.stringify({suite,cases},null,2))
else if (cmd === 'compare' && args.length) compare(args.map(f => JSON.parse(readFileSync(f,'utf8'))))
else throw Error('Expected run [report.json], cases, replay <id>, or compare <baseline.json> [candidate.json ...]')
