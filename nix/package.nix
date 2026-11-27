{
  lib,
  stdenv,
  rustPlatform,
  symlinkJoin,
  makeBinaryWrapper,
  installShellFiles,
  pkg-config,
  # Build dependencies
  libxkbcommon,
  freetype,
  fontconfig,
  harfbuzz,
  # Doc gen & terminfo
  ncurses,
  scdoc,
}: let
  cargoTOML = lib.importTOML ../Cargo.toml;

  unwrapped = rustPlatform.buildRustPackage (finalAttrs: {
    pname = "beer";
    version = cargoTOML.workspace.package.version;

    src = let
      fs = lib.fileset;
      s = ../.;
    in
      fs.toSource {
        root = s;
        fileset = fs.unions [
          (s + /crates)
          (s + /terminfo)
          (s + /doc)
          (s + /contrib)
          (s + /xtask)

          (s + /Cargo.lock)
          (s + /Cargo.toml)
        ];
      };

    cargoLock.lockFile = "${finalAttrs.src}/Cargo.lock";
    enableParallelBuilding = true;
    cargoBuildFlags = ["-p" "beer" "-p" "xtask"];
    useNextest = true;

    strictDeps = true;
    nativeBuildInputs = [
      pkg-config
      ncurses # tic
      scdoc # man page generation
      installShellFiles # installManPage
    ];

    buildInputs = [
      libxkbcommon
      freetype
      fontconfig
      harfbuzz
    ];

    postInstall =
      ''
        mkdir -p "$out/share/terminfo"
        tic -x -o "$out/share/terminfo" terminfo/beer.info

        # Generate the operational, configuration, and theme manuals with scdoc.
        # XXX: as far as I understand, xtask requires the canExecute line whereas
        # scdoc is just acquired for the correct arch, so those don't need to be
        # conditional. This is all too weird.
        scdoc < doc/beer.toml.5.scd > beer.toml.5
        scdoc < doc/beer-themes.7.scd > beer-themes.7
        scdoc < doc/beer.7.scd > beer.7
        installManPage beer.7 beer.toml.5 beer-themes.7

        # Desktop entry, scalable icon, and a commented example config.
        install -Dm644 contrib/dev.notashelf.beer.desktop \
          "$out/share/applications/dev.notashelf.beer.desktop"
        install -Dm644 contrib/dev.notashelf.beer.svg \
          "$out/share/icons/hicolor/scalable/apps/dev.notashelf.beer.svg"
        install -Dm644 contrib/beer.toml "$out/share/doc/beer/beer.toml.example"
      ''
      + lib.optionalString (stdenv.buildPlatform.canExecute stdenv.hostPlatform) ''
        $out/bin/xtask \
          generate generated # but who generates the generated? xtask, apparently

        # Install the generated documents.
        installManPage generated/man/beer.1
        installShellCompletion --cmd beer \
          --bash generated/completions/beer.bash \
          --zsh generated/completions/_beer \
          --fish generated/completions/beer.fish
      ''
      + ''
        rm "$out/bin/xtask"
      '';

    meta = {
      description = "Fast, software-rendered, Wayland-native terminal emulator";
      homepage = "https://github.com/NotAShelf/beer";
      license = lib.licenses.eupl12;
      maintainers = with lib.maintainers; [NotAShelf];
      mainProgram = "beer-unwrapped";
      platforms = lib.platforms.linux;
    };
  });
in
  symlinkJoin {
    pname = "beer";
    inherit (unwrapped) version meta;

    paths = [unwrapped];
    nativeBuildInputs = [makeBinaryWrapper];
    postBuild = ''
      wrapProgram "$out/bin/beer" \
        --prefix TERMINFO_DIRS : "${unwrapped}/share/terminfo"
    '';

    passthru = {inherit unwrapped;};
  }
