import { For, Show, createMemo, createSignal } from "solid-js"
import { createLatest } from "@opencode/plugin/gui"
import { Dashboard } from "./contract"
import { count, date, lastUsed, shortDate } from "./format"
import type { Models, Profile, Tokens } from "./schemas"
import { Badge, CopyButton, EmptyState, Fields, List, Notice, ReadState, Row, SearchField, Section, useDashboardState, useDialog, useHost } from "./ui"
import { ClipboardNotice, confirmAction, configureConnection, loginAccount, tokenForm } from "./actions"
import { ActionMenu } from "./action-menu"

export function TokensView(props: { now: number; revision?: string }) {
  const ctx = useHost(), ui = ctx.ui, open = useDialog()
  const state = useDashboardState()
  const [revision, setRevision] = createSignal(0)
  const [query, setQuery] = createSignal("")
  const live = createMemo((previous: string) => props.revision ?? previous, "initial")
  const refresh = () => setRevision((n) => n + 1)
  const report = createLatest(() => ({ revision: revision(), live: live() }), (_, signal) => ctx.main(Dashboard).tokens({ signal }))
  const rows = createMemo(() => report.latest?.filter((token) => `${token.name} ${token.id}`.toLowerCase().includes(query().trim().toLowerCase())) ?? [])
  const status = (token: typeof Tokens.Type[number]) => ["Active", "Disabled"].includes(token.status) && token.expiresAt !== null && token.expiresAt <= props.now ? "Expired" : token.status
  return <div class="exr-view"><section class="exr-section">
    <div class="exr-toolbar"><span /><ui.Button size="small" disabled={state()?.clipboardPending} onClick={() => tokenForm(open, undefined, refresh)}>Create token</ui.Button></div>
    <ClipboardNotice refresh={refresh} />
    <SearchField label="Search tokens" value={query()} onInput={setQuery} />
    <ReadState loading={report.loading} error={report.error} hasData={report.latest !== undefined} noun="tokens" />
    <Show when={report.latest}><List><For each={rows()} fallback={<EmptyState icon="lock" title={query() ? "No matching tokens" : "No API tokens yet"} description={query() ? "Try another name or token ID." : "Create your first token to connect an app."} />}>
      {(token) => <Row title={token.name} description={<><span class="exr-inline-start"><code class="exr-truncate" title={token.id}>{token.id}</code><CopyButton value={token.id} label="Copy token ID" /></span><span class="exr-token-dates"><ui.Tooltip value={`Created ${date(token.createdAt)}`}><span tabIndex={0}>Created {shortDate(token.createdAt)}</span></ui.Tooltip><span>·</span><ui.Tooltip value={`Expires ${date(token.expiresAt)}`}><span tabIndex={0}>Expires {shortDate(token.expiresAt)}</span></ui.Tooltip><span>·</span><ui.Tooltip value={`Last used ${date(token.lastUsedAt)}`}><span tabIndex={0}>Used {lastUsed(token.lastUsedAt, props.now)}</span></ui.Tooltip></span></>}>
        <Badge tone={status(token) === "Active" ? "success" : "neutral"}>{status(token)}</Badge>
        <Show when={token.fastMode !== null}><Badge>Fast: {token.fastMode ? "Allow" : "Block"}</Badge></Show>
        <ActionMenu label={`Actions for ${token.name}`} entries={[
          { label: "Rename", run: () => tokenForm(open, token, refresh) },
          { label: "Fast mode", disabled: !["Active", "Disabled"].includes(status(token)), items: [{ label: "Default", value: null }, { label: "Allow", value: true }, { label: "Block", value: false }].map((mode) => ({ label: mode.label, checked: (token.fastMode ?? null) === mode.value, run: () => confirmAction(open, { title: "Change Fast mode?", description: `${token.name}: ${mode.label.toLowerCase()}. Default inherits the server policy; allow and block override it.`, submit: "Save", input: { action: "token_fast_mode", id: token.id, enabled: mode.value, confirmed: true }, done: refresh }) })) },
          { label: token.status === "Disabled" ? "Enable" : "Disable", disabled: !["Active", "Disabled"].includes(status(token)), run: () => confirmAction(open, { title: token.status === "Disabled" ? "Enable token?" : "Disable token temporarily?", description: token.status === "Disabled" ? `${token.name} will work again with its existing secret.` : `${token.name} will stop authorizing new requests. You can enable it later without changing the secret.`, submit: token.status === "Disabled" ? "Enable" : "Disable", input: { action: "token_set_enabled", id: token.id, enabled: token.status === "Disabled", confirmed: true }, done: refresh }) },
          { label: "Rotate", disabled: state()?.clipboardPending || !["Active", "Disabled"].includes(status(token)), run: () => confirmAction(open, { title: "Rotate token?", description: `Replace ${token.name}. The old secret stops working immediately. The new secret is copied directly to your clipboard.`, submit: "Rotate and copy", input: { action: "token_rotate", id: token.id, confirmed: true }, danger: true, done: refresh }) },
          { label: "Revoke", disabled: token.status === "Revoked", run: () => confirmAction(open, { title: "Revoke token?", description: `${token.name} will stop authorizing new requests. This cannot be undone.`, submit: "Revoke", input: { action: "token_revoke", id: token.id, confirmed: true }, danger: true, done: refresh }) },
        ]} />
      </Row>}
    </For></List></Show>
  </section></div>
}

export function ModelsView(props: { revision?: string }) {
  const ctx = useHost(), ui = ctx.ui
  const [query, setQuery] = createSignal("")
  const [selected, setSelected] = createSignal<readonly string[]>([])
  const features = [{ id: "reasoning", label: "Reasoning" }, { id: "tools", label: "Tools" }, { id: "image_input", label: "Image input" }, { id: "image_generation", label: "Image generation" }, { id: "image_editing", label: "Image editing" }, { id: "embeddings", label: "Embeddings" }]
  const live = createMemo((previous: string) => props.revision ?? previous, "initial")
  const report = createLatest(live, (_, signal) => ctx.main(Dashboard).models({ signal }))
  const platform = (model: typeof Models.Type[number]) => model.source === "platform" ? "Platform API" : model.platformFallback ? "Platform API fallback" : ""
  const rows = createMemo(() => report.latest?.filter((model) => `${model.name} ${model.id} ${platform(model)} ${(model.capabilities ?? []).join(" ").replaceAll("_", " ")}`.toLowerCase().includes(query().trim().toLowerCase()) && selected().every((id) => model.capabilities?.includes(id))) ?? [])
  return <div class="exr-view"><section class="exr-section">
    <SearchField label="Search models" value={query()} onInput={setQuery} />
    <div class="exr-model-filters" role="group" aria-label="Filter models by capability">
      <button type="button" aria-pressed={selected().length === 0} onClick={() => setSelected([])}>All</button>
      <For each={features}>{(feature) => <button type="button" aria-pressed={selected().includes(feature.id)} onClick={() => setSelected((old) => old.includes(feature.id) ? old.filter((id) => id !== feature.id) : [...old, feature.id])}>{feature.label}</button>}</For>
    </div>
    <ReadState loading={report.loading} error={report.error} hasData={report.latest !== undefined} noun="models" />
    <Show when={report.latest}><List><For each={rows()} fallback={<EmptyState icon="models" title={query() || selected().length ? "No matching models" : "No models available"} description={query() || selected().length ? "Try another model name, ID or capability selection." : "Refresh the catalog after connecting an account."} />}>
      {(model) => <Row title={model.name || model.id} description={<><code class="exr-truncate" title={model.id}>{model.id}</code><span class="exr-inline-start"><For each={features.filter((feature) => model.capabilities?.includes(feature.id))}>{(feature) => <Badge>{feature.label}</Badge>}</For><Show when={platform(model)}>{(label) => <Badge>{label()}</Badge>}</Show></span></>}>
        <ui.Tooltip value={`${count(model.context)} token context window`}><span class="exr-model-context">{count(model.context)}<span class="exr-caption">context</span></span></ui.Tooltip><CopyButton value={model.id} label={`Copy ${model.id} ID`} />
      </Row>}
    </For></List></Show>
  </section></div>
}

export function SettingsView(props: { profile: { readonly latest: typeof Profile.Type | undefined; readonly loading: boolean; readonly error: unknown }; refreshProfile(): void }) {
  const ctx = useHost(), ui = ctx.ui, open = useDialog()
  const changed = () => { props.refreshProfile(); void ctx.main(Dashboard).refresh({ signal: ctx.signal }).catch(() => {}) }
  return <div class="exr-view">
    <ClientUpdates refreshProfile={props.refreshProfile} />
    <Section title="Connection" action={<ui.Button size="small" disabled={!props.profile.latest?.connection} onClick={() => configureConnection(open, props.profile.latest!, changed)}>Configure</ui.Button>}>
      <ReadState loading={props.profile.loading} error={props.profile.error} hasData={!!props.profile.latest} noun="profile" />
      <Show when={props.profile.latest}>{(profile) => <>
        <List><Row title={profile().mode} description={<code class="exr-wrap">{profile().destination}</code>} />
          <For each={profile().fields}>{(field) => <Row title={field.label} description={<span class="exr-wrap">{field.value}</span>} />}</For>
        </List>
        <Show when={profile().mode === "Standalone"}><div class="exr-section-heading exr-subheading"><h4>Local accounts</h4><ui.Button size="small" onClick={() => loginAccount(open, undefined, changed)}>Add account</ui.Button></div><List><For each={profile().accounts} fallback={<Row title="No accounts yet" description="Add an account to get started." />}>{(account) => <Row title={account.email}><Badge>{account.state}</Badge><ui.Menu label={`Actions for ${account.email}`} trigger="icon" items={[
          { label: "Reauthorize account", onSelect: () => loginAccount(open, account, changed) },
          { label: "Disable account", disabled: account.state === "disabled", onSelect: () => confirmAction(open, { title: "Disable account?", description: `New requests will stop using ${account.email}. Existing responses can finish. Reauthorize it to enable it again.`, submit: "Disable account", input: { action: "account_disable", account: account.id, confirmed: true }, danger: true, done: changed }) },
        ]} /></Row>}</For></List><p class="exr-caption">The standalone API runs while this desktop bridge is open. An attached exr serve remains running when it closes.</p></Show>
      </>}</Show>
    </Section>
  </div>
}

function ClientUpdates(props: { refreshProfile(): void }) {
  const ctx = useHost(), ui = ctx.ui, open = useDialog()
  const [checking, setChecking] = createSignal(false), [error, setError] = createSignal(false)
  const state = useDashboardState()
  const update = () => state()?.update
  const check = async () => {
    if (checking()) return
    setChecking(true); setError(false)
    try { await ctx.main(Dashboard).update({ signal: ctx.signal }) }
    catch { setError(true) }
    finally { setChecking(false) }
  }
  return <Section title="Client updates"><div class="exr-update" data-available={update()?.available ? "" : undefined}>
        <List><Row title={<span class="exr-inline-start exr-update-title"><Show when={update()?.available}><ui.Icon name="download" size="small" /></Show>{update()?.available ? "An update is available" : update() ? "You're up to date" : "Not checked"}</span>} description={update() ? `exr ${update()!.current}${update()!.available ? ` → ${update()!.latest}` : ""}` : "No release information available."}>
        <ui.Button busy={checking()} onClick={() => void check()}>Check updates</ui.Button><Show when={update()?.available}><ui.Button variant="contrast" onClick={() => confirmAction(open, { title: "Update exr?", description: `Install ${update()!.latest} using the existing installation method and prefix. Settings, accounts and keys are preserved. Reopen the dashboard after installation.`, submit: "Install update", input: { action: "update_install", confirmed: true }, done: props.refreshProfile })}>Install update</ui.Button></Show></Row></List>
      <Show when={error()}><Notice tone="warning">Update check unavailable or disabled by EXR_NO_UPDATE_CHECK.</Notice></Show>
    </div></Section>
}
