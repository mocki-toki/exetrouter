{
  lib,
  fetchurl,
  rustPlatform,
  makeWrapper,
  openssh,
  wl-clipboard,
  xclip,
  stdenv,
  pkg-config,
  sqlite,
  zstd,
}: let
  manifest = builtins.fromTOML (builtins.readFile ../Cargo.toml);
  dubias = name: hash: fetchurl {
    url = "https://raw.githubusercontent.com/Ikaleio/dubias/fec1f13a4a747eddbe6b787dd07d4d70a6eb5c08/${name}";
    inherit hash;
  };
in
  rustPlatform.buildRustPackage {
    pname = "exetrouter";
    version = manifest.package.version;
    src = lib.cleanSourceWith {
      src = lib.cleanSource ../.;
      # Raw/path-flake consumers may have local Cargo build artifacts.
      filter = path: type: !(type == "directory" && builtins.baseNameOf path == "target");
    };
    cargoLock.lockFile = ../Cargo.lock;
    cargoLock.outputHashes = {
      "tokio-tungstenite-0.28.0" = "sha256-V1xmnrfRWOcZZogelZEA4vvyMj2awCfHVA5/glQ6KAI=";
      "tungstenite-0.27.0" = "sha256-VVHhk7l9J/sEmG3q/UuV/sQ3f+fGsmq5vumSy8vbMvw=";
    };
    nativeBuildInputs = [makeWrapper pkg-config];
    buildInputs = [sqlite zstd];
    # CLI fixtures require host timezone data; run Rust tests in the dev shell.
    doCheck = false;
    postInstall = ''
      bank=$out/share/exetrouter/dubias
      mkdir -p "$bank"
      ln -s ${dubias "LICENSE" "sha256-I4r7V+SYmQdC+Euc5hZ7TiVqwGEEqZOM6VO8QcFL6lE="} "$bank/LICENSE"
      ln -s ${dubias "data/unified_bank.json" "sha256-GWjMQEJ9T2tDfHYwl1/mDljrAQvVOuFeMlvzTqqueJk="} "$bank/unified_bank.json"
      ln -s ${dubias "data/shared_detector.bin" "sha256-ORCmBBkU/c7hi1W71+IQodWRZAhzZdgek0AjVJqLCoI="} "$bank/shared_detector.bin"
      wrapProgram "$out/bin/exrd" --set-default EXR_DUBIAS_DIR "$bank"
      wrapProgram "$out/bin/exr" --set-default EXR_DUBIAS_DIR "$bank" --prefix PATH : ${lib.makeBinPath (
        [openssh] ++ lib.optionals stdenv.hostPlatform.isLinux [wl-clipboard xclip]
      )}
    '';
    meta = {
      description = manifest.package.description;
      homepage = manifest.package.repository;
      license = lib.licenses.mit;
      mainProgram = "exr";
      platforms = ["x86_64-linux" "aarch64-linux" "aarch64-darwin"];
    };
  }
