# ExetRouter Dashboard for Rune

Use [Anomaly's Rune UI kit](https://github.com/anomalyco/anomaly-rune-ui) as the primary reference for this dashboard's interface. Before changing the UI, find the closest example in the Anomaly Studio showcase and read the component and the code that uses it. Follow the relevant patterns for layout, theme, state, focus, and keyboard navigation. Use the native `exr` dashboard as the reference for shared product behavior.

Implement those patterns through the public Rune Psychoscript API supported by the host. Check the contract in `plugin.toml` and the Rune revision pinned in the target OpenCode Rune host's `Cargo.toml` before adopting a pattern from the showcase. The showcase's Rust components are references, not dependencies of this plugin.
