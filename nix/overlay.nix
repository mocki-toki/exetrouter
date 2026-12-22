final: _prev: {
  exetrouter = final.callPackage ./package.nix {};
  exetrouter-opencode-plugin = final.callPackage ./opencode-plugin.nix {};
  exetrouter-opencode-rune-plugin = final.callPackage ./opencode-rune-plugin.nix {};
}
