import type { Crash } from '../api/diagnostics'
import { icons } from '../controls'
import { setNotice } from '../feedback'
import { t } from '../i18n'
import { el, tx } from '../render'
import { state } from '../state'
import type { MissionGuard } from '../types'
import { esc } from '../ui'
import { views } from '../views'

export function missionGuard(crash: Crash): MissionGuard | undefined {
  if ((crash.exceptionCode ?? crash.exitCode) !== 0xc0000005 ||
      crash.faultingModule !== 'larp-image-b99f876b74d4a77f.dll') return
  if (crash.faultingOffset === 0x3de5cea) return 'catering'
  if (crash.faultingOffset === 0x3de5030) return 'scriptRead'
}

function guardName(guard: MissionGuard): string {
  return guard === 'catering' ? tx('Catering or parachute mission workaround') : tx('Mission script read workaround')
}

function recoveryOffer(crash: Crash): string {
  const guard = missionGuard(crash)
  if (!guard) return ''
  return `<div class="callout">
    <p class="callout-text"><strong>${guardName(guard)}</strong><br>
      ${tx('Make a copy of your save first. This workaround can change what the mission saves.')}</p>
    <div class="console-actions">
      <button type="button" class="btn sm" data-action="saves-backup" data-destination="${esc(state.config.paths.dataDir)}">${tx('Back up now')}</button>
      <button type="button" class="btn sm" data-action="mission-once">${tx('Try on next start only')}</button>
    </div>
  </div>`
}

function updateRecovery(): void {
  const host = el('mission-recovery')
  if (!host) return
  if (state.missionOnce && state.missionOnce.dataDir !== state.config.paths.dataDir) state.missionOnce = undefined
  const once = state.missionOnce
  const guard = once?.guard ?? state.config.missionGuard
  host.hidden = !guard
  const key = guard ? guard + (once ? '-once' : '-saved') : ''
  if (host.dataset.guard === key) return
  host.dataset.guard = key
  host.innerHTML = guard ? `
    <span class="callout-text">${guardName(guard)} · ${once ? tx('Next start only') : tx('Kept for future starts')}</span>
    ${once ? `<button type="button" class="btn sm" data-action="mission-keep">${tx('Keep enabled')}</button>` : ''}
    <button type="button" class="btn sm" data-action="mission-off">${once ? tx('Cancel') : tx('Turn off')}</button>` : ''
}

export function renderCrashCard(crash: Crash): string {
  const code = crash.exitCode == null ? '' : '0x' + crash.exitCode.toString(16).toUpperCase().padStart(8, '0')
  const details = [code, crash.faultingModule].filter(Boolean).join(' · ')
  const title = crash.confidence === 'unknown'
    ? tx('Possible cause · {0}', t(crash.likelyCause))
    : tx(crash.likelyCause)
  return `
    <div class="crash-head">
      <h2 id="crash-title" dir="auto">${title}</h2>
      <button type="button" class="notice-close" id="dismiss-crash" aria-label="${tx('Dismiss')}">${icons.close}</button>
    </div>
    <ol>${crash.nextSteps.map(step => `<li><bdi>${tx(step)}</bdi></li>`).join('')}</ol>
    ${recoveryOffer(crash)}
    <div class="console-actions">
      <button type="button" class="btn sm primary" data-action="copy-diagnostics">${icons.copy}<span>${tx('Copy report')}</span></button>
      <button type="button" class="btn sm" data-action="report-issue">${tx('Report issue')}</button>
      <button type="button" class="btn sm" id="view-crash-log" data-tab="Logs">${icons.console}<span>${tx('View log')}</span></button>
      ${details ? `<code dir="ltr">${esc(details)}</code>` : ''}
    </div>`
}

// IDs describe the diagnosis and can recur on a later run. An active status
// clears the previous diagnosis, including a notice the player dismissed.
let announcedCrash: string | undefined
let crashNotice: typeof state.notice

export function updateCrashCard(): void {
  updateRecovery()
  const host = el('crash-card')
  const crash = state.process?.crash
  if (crashNotice && (host || !crash)) {
    if (state.notice === crashNotice) setNotice()
    crashNotice = undefined
  }
  if (!crash) announcedCrash = undefined
  if (!host) {
    if (crash && announcedCrash !== crash.id) {
      announcedCrash = crash.id
      setNotice('The game closed unexpectedly', true, [
        { label: 'View crash details', action: 'view-crash', primary: true },
      ])
      crashNotice = state.notice
      el('notice')?.scrollIntoView({ block: 'nearest' })
    }
    return
  }
  if (!crash) {
    if (host.hidden) return
    host.hidden = true
    host.replaceChildren()
    return
  }
  // Chrome also refreshes on unrelated settings and hardware changes.
  // Keep focus and selection in the card until the next run or dismissal.
  if (!host.hidden && announcedCrash === crash.id) return
  announcedCrash = crash.id
  host.innerHTML = renderCrashCard(crash)
  host.hidden = false
  el('dismiss-crash')!.onclick = () => {
    if (state.updateInstalling || !state.process) return
    state.process.crash = null
    views.updateChrome()
    el('topbar-launch')?.focus({ preventScroll: true })
  }
  // The delegated data-tab handler navigates after this local click handler.
  el('view-crash-log')!.onclick = () => {
    if (state.updateInstalling) return
    state.logFilter = 'problems'
    state.logSearch = ''
    state.autoScroll = true
  }
  host.scrollIntoView({ block: 'nearest' })
}
