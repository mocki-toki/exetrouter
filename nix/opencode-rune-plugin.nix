{
  lib,
  stdenvNoCC,
  nodejs,
  python3,
}: let
  manifest = builtins.fromTOML (builtins.readFile ../clients/opencode-rune/plugin.toml);
in
  stdenvNoCC.mkDerivation {
    pname = "exetrouter-opencode-rune-plugin";
    inherit (manifest) version;
    src = lib.cleanSource ../clients/opencode-rune;
    dontBuild = true;
    installPhase = ''
      runHook preInstall
      mkdir -p "$out"
      install -m644 plugin.toml *.js "$out/"
      runHook postInstall
    '';
    doInstallCheck = true;
    nativeInstallCheckInputs = [nodejs python3];
    installCheckPhase = ''
      runHook preInstallCheck
      test -s "$out/${manifest.entry}"
      test -s "$out/${manifest.app}"

      # Recreate the offline host's source layout around the installed plugin.
      mkdir clients scripts tests
      ln -s "$out" clients/opencode-rune
      cp ${../scripts/test-rune-plugin.py} scripts/test-rune-plugin.py
      cp ${../tests/rune_host.js} tests/rune_host.js
      cp ${../tests/rune_dashboard.js} tests/rune_dashboard.js
      python3 scripts/test-rune-plugin.py
      runHook postInstallCheck
    '';
    meta = {
      description = "ExetRouter dashboard for OpenCode Rune Desktop";
      homepage = "https://github.com/mocki-toki/exetrouter";
      license = lib.licenses.mit;
      platforms = ["x86_64-linux" "aarch64-linux" "aarch64-darwin"];
    };
  }
