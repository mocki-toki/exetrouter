export function catalog() {
  return { providers: { exetrouter: {
    name: "ExetRouter", package: "@opencode/ai/providers/openai/responses",
    models: { "test-reasoner": {
      name: "Synthetic Reasoner", limit: { context: 100000, input: 80000, output: 0 },
      capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
      settings: { reasoningEffort: "low", reasoningSummary: "none", textVerbosity: "low" },
      variants: ["low", "high", "future"].map((id) => ({ id, settings: { reasoningEffort: id } })),
    } },
  } } }
}

export function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}
