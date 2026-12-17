import { Schema } from "effect"

export const CatalogStatus = Schema.Struct({
  state: Schema.Literals(["needs_token", "ready", "stale", "error"]),
  baseURL: Schema.String,
  models: Schema.Number,
  fetchedAt: Schema.NullOr(Schema.Number),
})
export type CatalogStatus = typeof CatalogStatus.Type

export const SessionAccount = Schema.Struct({
  key: Schema.String, model: Schema.String, observedAt: Schema.Number,
  resource: Schema.optionalKey(Schema.Literals(["codex", "platform"])),
})
export type SessionAccount = typeof SessionAccount.Type
