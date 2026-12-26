import { createHash } from "node:crypto"
import { Integration, Plugin, Provider } from "@opencode/plugin"
import { Catalog, persistentVariant, providerID, providerPackage } from "./catalog"
import { options } from "./options"
import { Accounts, ExetRouter } from "./rpc"
import { SessionAccounts, observeHeader } from "./session-account"
import { registerReplay } from "./replay"

export default Plugin.define({
  id: "exetrouter",
  async setup(ctx) {
    const config = options(ctx.options)
    const version = /^v?2\.(\d+)\.\d+(?:[-+]|$)/.exec(ctx.app?.version ?? "")
    const supportsPersistent = version !== null && Number(version[1]) >= 6
    await ctx.integration.transform((editor) => {
      editor.method.update({ integrationID: providerID, method: { type: "key", label: "ExetRouter token" } })
      editor.method.update({ integrationID: providerID, method: { type: "env", names: ["EXETROUTER_TOKEN"] } })
      editor.update(providerID, (integration) => { integration.name = "ExetRouter" })
    })
    const auth = async () => {
      const connection = await ctx.integration.connection.active(providerID)
      if (!connection) return undefined
      const credential = await ctx.integration.connection.resolve(connection)
      return credential?.type === "key" && credential.key ? { connection, token: credential.key } : undefined
    }
    const catalog = new Catalog(config, auth, () => ctx.provider.reload())

    await ctx.provider.transform((editor) => {
      editor.add({
        info: {
          ...Provider.Info.empty(providerID),
          integrationID: Integration.ID.make(providerID),
          name: "ExetRouter",
          activation: "enabled",
          package: providerPackage,
          settings: {
            baseURL: config.baseURL,
            transport: config.transport,
            store: false,
            // Keep the checkpoint portable across Codex and its linked Platform project.
            compaction: { type: "summary" },
          },
        },
        models: (catalog.inventory?.models ?? []).map((model) => supportsPersistent ? model : {
          ...model,
          variants: model.variants.filter(({ id }) => id !== persistentVariant),
        }),
        sourceConnection: catalog.inventory?.connection,
      })
    })
    await catalog.restore()
    const replayHeaders = await registerReplay(ctx, config.baseURL, auth)
    await ctx.rpc.register(ExetRouter, {
      status: async () => catalog.status,
      refresh: () => catalog.refresh(),
    })
    const accounts = new SessionAccounts((sessionID, account) => { void accountRpc.events.emit("changed", { sessionID, account }).catch(() => {}) })
    const accountRpc = await ctx.rpc.register(Accounts, { get: async ({ sessionID }) => accounts.get(sessionID) })
    await ctx.session.hook("model.request", async (event) => {
      await replayHeaders?.(event)
      if (event.model.providerID === providerID && event.sessionID) {
        event.headers["x-exetrouter-session"] = createHash("sha256").update(event.sessionID).digest("hex")
      }
      accounts.request(event)
      if (event.kind === "primary" && event.model.providerID === providerID) event.headers[observeHeader] = "true"
    })
    await ctx.session.hook("http.response", (event) => accounts.http(event), { providerID })
    await ctx.session.hook("experimental.ws.receive", (event) => accounts.websocket(event), { providerID })

    const events = new AbortController()
    const watch = (async () => {
      try {
        for await (const _ of ctx.event.subscribe({ types: ["credential.updated", "credential.switched"], signal: events.signal })) {
          await catalog.refresh()
        }
      } catch { /* Closed with the plugin or an unavailable service. No payload/error logging. */ }
    })()
    const timer = setInterval(() => { void catalog.refresh().catch(() => {}) }, config.refreshSeconds * 1000)
    // Load the plugin before waiting for a slow or unavailable model endpoint.
    void catalog.refresh().catch(() => {})
    return async () => {
      clearInterval(timer)
      events.abort()
      await catalog.close()
      await watch
    }
  },
})
