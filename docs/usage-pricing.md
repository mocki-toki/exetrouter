# Usage: estimated API price

The Usage dashboard offers **USD estimate** next to Tokens and Requests. It
shows an OpenAI Standard API equivalent. This is separate from ChatGPT
subscription fees, invoices, reset credits and the organization's reported
[Platform costs](platform-api.md#costs-not-free-credit-balances).

The router [refreshes prices in the background](model-catalog.md#automatic-discovery)
from [OpenAI's Standard token tables](https://developers.openai.com/api/docs/pricing.md).
It keeps the last usable rates if the feed is unavailable. Prices are matched
by exact ID; no price is inferred from a related model. The bundled snapshot
includes GPT-6.3 Astra and the corrected GPT-5.6 Sol short-context rates of
$5 input, $0.50 cached input and $30 output per million tokens.

- **Codex** usage, including earlier requests, uses the current API-equivalent
  rates when reported.
- **Platform** usage uses the estimate frozen with the final token counters.
  Later price updates do not reprice it. If no estimate could be recorded,
  the request stays unpriced, even after a price becomes available.

For a request with known counters the estimate is
`((input - cached) × input_rate + cached × cached_rate + output × output_rate) / 1,000,000`
using USD per million tokens. Above **272,000 input tokens**, long-context
rates apply to the entire request where published. Embeddings use their
input rate. The router calculates each request before grouping and stores
Platform estimates in integer nanodollars. Estimates exclude tool and storage
fees, separate cache-write charges, and regional, Fast, Batch, Flex and
promotional adjustments.

Unknown counters and unpriced models (including images with no separate
text/image counts) are omitted and counted in `unpriced_requests`. The cost
is null when no requests can be priced. A partial estimate is a subtotal.
