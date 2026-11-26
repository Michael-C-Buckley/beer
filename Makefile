# - make            # build the release binary
# - make install    # install under $(PREFIX), honouring $(DESTDIR)
# - make uninstall
# - make bench      # run the benchmarks, passing BENCH_ARGS to criterion
#
# Override PREFIX/DESTDIR as usual, e.g. `make install PREFIX=/usr DESTDIR=pkg`.

PREFIX ?= /usr/local
DESTDIR ?=

BINDIR := $(DESTDIR)$(PREFIX)/bin
MANDIR := $(DESTDIR)$(PREFIX)/share/man
TERMINFODIR := $(DESTDIR)$(PREFIX)/share/terminfo
APPDIR := $(DESTDIR)$(PREFIX)/share/applications
ICONDIR := $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps
DOCDIR := $(DESTDIR)$(PREFIX)/share/doc/beer

CARGO ?= cargo
SCDOC ?= scdoc
TIC ?= tic
INSTALL ?= install

APPID := dev.notashelf.beer

GENERATEDDIR := target/generated
COMPLETIONS := beer.bash _beer beer.fish beer.nu beer.elv beer.ps1
GENERATED := $(addprefix $(GENERATEDDIR)/completions/,$(COMPLETIONS)) \
             $(GENERATEDDIR)/man/beer.1
XTASK := $(CARGO) run --quiet --locked --package xtask --

.PHONY: all build bench generate man install install-bin install-man \
        install-completions install-terminfo install-desktop install-doc \
        uninstall clean

all: build

build: generate
	$(CARGO) build --release --locked

BENCH_ARGS ?=

bench:
	$(CARGO) bench --locked --package beer -- $(BENCH_ARGS)

generate: $(GENERATED)

$(GENERATED) &: Cargo.toml Cargo.lock \
               crates/beer-cli/Cargo.toml crates/beer-cli/src/lib.rs \
               xtask/Cargo.toml xtask/src/main.rs
	$(XTASK) generate $(GENERATEDDIR)

man: beer.1 beer.toml.5 beer-themes.7 beer.7

beer.1: $(GENERATEDDIR)/man/beer.1
	cp $(GENERATEDDIR)/man/beer.1 $@
beer.toml.5: doc/beer.toml.5.scd
	$(SCDOC) < $< > $@
beer-themes.7: doc/beer-themes.7.scd
	$(SCDOC) < $< > $@
beer.7: doc/beer.7.scd
	$(SCDOC) < $< > $@

install: install-bin install-man install-completions install-terminfo \
         install-desktop install-doc

install-bin: build
	$(INSTALL) -Dm755 target/release/beer $(BINDIR)/beer

install-man: man
	$(INSTALL) -Dm644 beer.1 $(MANDIR)/man1/beer.1
	$(INSTALL) -Dm644 beer.toml.5 $(MANDIR)/man5/beer.toml.5
	$(INSTALL) -Dm644 beer-themes.7 $(MANDIR)/man7/beer-themes.7
	$(INSTALL) -Dm644 beer.7 $(MANDIR)/man7/beer.7

install-completions: generate
	$(INSTALL) -Dm644 $(GENERATEDDIR)/completions/beer.bash \
	  $(DESTDIR)$(PREFIX)/share/bash-completion/completions/beer
	$(INSTALL) -Dm644 $(GENERATEDDIR)/completions/_beer \
	  $(DESTDIR)$(PREFIX)/share/zsh/site-functions/_beer
	$(INSTALL) -Dm644 $(GENERATEDDIR)/completions/beer.fish \
	  $(DESTDIR)$(PREFIX)/share/fish/vendor_completions.d/beer.fish

install-terminfo:
	$(INSTALL) -d "$(TERMINFODIR)"
	$(TIC) -x -o "$(TERMINFODIR)" terminfo/beer.info

install-desktop:
	$(INSTALL) -Dm644 contrib/$(APPID).desktop $(APPDIR)/$(APPID).desktop
	$(INSTALL) -Dm644 contrib/$(APPID).svg $(ICONDIR)/$(APPID).svg

install-doc:
	$(INSTALL) -Dm644 contrib/beer.toml $(DOCDIR)/beer.toml.example

uninstall:
	$(RM) $(BINDIR)/beer
	$(RM) $(MANDIR)/man1/beer.1 $(MANDIR)/man5/beer.toml.5 $(MANDIR)/man7/beer-themes.7
	$(RM) $(MANDIR)/man7/beer.7
	$(RM) $(DESTDIR)$(PREFIX)/share/bash-completion/completions/beer
	$(RM) $(DESTDIR)$(PREFIX)/share/zsh/site-functions/_beer
	$(RM) $(DESTDIR)$(PREFIX)/share/fish/vendor_completions.d/beer.fish
	$(RM) $(APPDIR)/$(APPID).desktop $(ICONDIR)/$(APPID).svg
	$(RM) $(DOCDIR)/beer.toml.example

clean:
	$(RM) beer.1 beer.toml.5 beer-themes.7 beer.7
	$(CARGO) clean
