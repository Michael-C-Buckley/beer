beer.toml(5)

# NAME

beer.toml - configuration file for _beer_(1)

# DESCRIPTION

By default, *beer* reads _beer.toml_ from _$XDG_CONFIG_HOME/beer/_ (or
_~/.config/beer/_ if *XDG_CONFIG_HOME* is unset or empty), then loads the
_\*.toml_ files in that directory's _beer.d/_ subdirectory in filename order.
Later files override earlier settings. Drop-ins load even without _beer.toml_
present.

Before that, *beer* loads the same files from _beer/_ under each directory in
*XDG_CONFIG_DIRS* (_/etc/xdg_ if unset or empty), the last directory first, so
a system-wide configuration sits beneath the user's.

Paths supplied through *BEER_CONFIG* (colon-separated) or *--config*
(repeatable) bypass default discovery, including _beer.d/_. Paths from
*BEER_CONFIG* are loaded before paths from *--config*. Settings not supplied
by the loaded files use their built-in defaults. Unknown keys are ignored.

Colours are X11 specs: either _#rrggbb_ or _rgb:rr/gg/bb_ (1-4 hex digits per
channel).

# [main]

*font* = _string_
	Primary font family, resolved via fontconfig. Default _monospace_.

*font-size* = _number_
	Font size in pixels. Default _16_. With *render-style* _kitty_ a fraction
	is kept, so _14.67_ matches 11pt at 96 dpi. With _foot_ the size on the
	output rounds to whole pixels.

*font-bold* = _string_, *font-italic* = _string_, *font-bold-italic* = _string_
	Font families for the bold, italic, and bold-italic styles. Unset resolves
	the primary family's corresponding style through fontconfig.

*font-fallback* = _array of string_
	Fallback families, tried in order for code points the primary family lacks,
	before fontconfig coverage matching. Default empty.

*font-features* = _array of string_
	OpenType feature settings applied while shaping. Each entry is a four-letter
	tag with an optional value: _ss01_ or _+ss01_ enables a feature, _-liga_
	disables it, and _cv01=2_ sets an explicit value. Default empty.

*font-variations* = _array of string_
	Variation-axis settings for variable fonts, each _tag=value_ (for example
	_wght=550_ or _slnt=-8_), applied to the primary family and its style and
	fallback variants. Unnamed axes keep their default and static fonts are
	unaffected. Default empty.

*ligatures* = _bool_
	Shape each row's runs so ligatures and contextual alternates form. When
	_false_, cells render in isolation. Default _true_.

*hinting* = _none_ | _slight_ | _normal_
	Outline grid-fitting strength. _none_ disables grid-fitting, _slight_ uses
	the light autohinter (grayscale only), and _normal_ keeps the FreeType
	default. Unset, it follows fontconfig's _hinting_ and _hintstyle_ for the
	primary font.

*adjust-cell-width* = _integer_, *adjust-cell-height* = _integer_
	Pixels added to the cell width and height. Negative values tighten the
	grid. Scaled with the output. Default _0_ each.

*adjust-baseline* = _integer_
	Pixels the text baseline is shifted down within the cell. Default _0_.

*thicken* = _bool_
	Thicken every glyph by one coverage pixel, a light synthetic weight applied
	on top of any real or synthetic bold. Default _false_.

*glyph-overflow* = _never_ | _always_ | _when-followed-by-space_
	What happens to a glyph too wide for its cell, such as an icon or symbol
	from a proportional fallback font or a Nerd Font. _never_ narrows fallback
	glyphs to the cell and leaves the configured fonts to overflow freely.
	_always_ lets it spread into the next cell whatever that holds.
	_when-followed-by-space_ (the default) spreads it only into a blank next
	cell with the same background and narrows it otherwise.

*subpixel* = _none_ | _rgb_ | _bgr_
	Subpixel (LCD) antialiasing order. _none_ (the default) renders grayscale
	coverage. _rgb_ and _bgr_ enable horizontal LCD rendering; pick the one
	matching the display's physical subpixel layout, as the wrong choice
	produces colour fringing. Colour glyphs (emoji) are unaffected.

*render-style* = _foot_ | _kitty_
	Which terminal's text rendering to follow where the two differ. _foot_ (the
	default) rounds the cell height from the ascender and descender separately,
	blends _linear-corrected_ when *alpha-blending* is unset, and draws box,
	block, braille and powerline glyphs from Foot's geometry. _kitty_ rounds
	the ascender and line height up once each, blends _linear_, and draws those
	glyphs with Kitty's supersampled renderer, including in OSC 66 sized text.

*term* = _string_
	The _TERM_ value exported to child processes. Default _beer_, which uses
	the bundled terminfo entry. Beer uses *infocmp*(1) to verify that _beer_
	or _beer-256color_ is usable from the child's environment and working
	directory. If the check fails, Beer logs a warning and uses
	_xterm-256color_ instead. Other values are used as is. Remote hosts need
	the entry too: see *[shell-integration]* _ssh-terminfo_, or install the
	package's _terminfo_ output there.

*app-id* = _string_
	Wayland _app_id_ for the toplevel, used by the compositor for grouping,
	icons, and window rules. Default _dev.notashelf.beer_.

*title* = _string_
	Initial window title, until an application sets one via OSC 0/2. Default
	_beer_.

*maximized* = _bool_
	Open the window maximized. Default _false_.

*decorations* = _server_ | _client_ | _none_
	Request server-side decorations, request client-side decorations, or leave
	the window undecorated. Default _server_.

*initial-cols* = _integer_, *initial-rows* = _integer_
	Initial window size in character cells. Default _80_ by _24_. A tiling
	compositor may override the requested size.

*pad-x* = _integer_, *pad-y* = _integer_
	Inner padding in pixels between the window edge and the cell grid.
	Default _2_ each.

*word-delimiters* = _string_
	Characters that break a word for double-click selection. Unset keeps the
	built-in set (whitespace and common punctuation, keeping _.-/:~\__ inside
	words).

*idle-inhibit* = _bool_
	While the window is focused, ask the compositor not to blank the screen or
	start the screensaver (idle-inhibit-v1). A backgrounded window stops
	inhibiting. Default _false_.

*confirm-close* = _bool_
	Prompt for _y_/_n_ confirmation before closing a window whose terminal has
	a foreground job running (the foreground process group is not the shell).
	Default _false_.

*server-resident* = _bool_
	Keep a *--server* process alive after its last window closes. When _false_,
	the server exits with its last window. Default _true_.

*restore-sessions* = _bool_
	In a resident *--server* process, closing a window keeps its tabs and
	their shells running. *beer --list* prints the kept windows, newest first,
	with each tab's foreground program and directory. *beer --reattach* brings
	back the newest one and *beer --reattach=N* the Nth in that list. Both open
	a new window when none are kept, and an _N_ past the end fails. A shell
	that exits meanwhile closes its tab. Default _false_.

*detached-lifetime* = _integer_
	Seconds a closed window's tabs wait for *--reattach* before their shells
	are killed, or _0_ to keep them until they exit. Default _86400_.

*saved-scrollback* = _integer_
	Scrollback lines a saved session keeps for each tab, above its screen.
	Older lines are left out of the file and do not come back after a
	restart. Default _10000_.

*resume-programs* = [_string_, ...]
	Executable names, such as _"claude"_ or _"nvim"_, that a tab restored
	after a server restart may start again in their own directory, from the
	command they reported with Program Resume (*OSC 7577*). Only with
	*restore-sessions*. Empty, the default, sets no *OSC7577_TOKEN* and resumes
	nothing.

# [colors]

*foreground* = _color_, *background* = _color_
	Default text and background colours. Default _#c5c8c6_ on _#181818_.

*cursor* = _color_
	Cursor colour. Unset follows the cell under the cursor.

*selection-foreground* = _color_, *selection-background* = _color_
	Selection colours. The background defaults to _#44475a_.

*regular* = _[8 colors]_, *bright* = _[8 colors]_
	The eight regular (indices 0-7) and bright (8-15) palette entries. Unset
	entries keep the xterm defaults.

*match-background* = _color_, *match-current-background* = _color_
	Highlight colours for search matches and the focused match.

*tab-background* = _color_, *tab-foreground* = _color_
	The tab-bar strip and the labels of the tabs running in the background.
	Default _#1c1c1c_ and _#b0b0b0_.

*tab-active-background* = _color_, *tab-active-foreground* = _color_
	The plate and label of the tab on screen. Default _#768298_ and _#ffffff_.

*tab-unread* = _color_
	The *[tabs]* _unread-indicator_ marker. Default _#fabd2f_.

*alpha* = _float_
	Background opacity, _0.0_ (transparent) to _1.0_ (opaque). Default _1.0_.

*bold-as-bright* = _bool_
	Render bold text with the bright palette variant. Default _true_.

*alpha-blending* = _native_ | _linear_ | _linear-corrected_
	How glyph coverage is composited over the background. _native_ blends in
	sRGB space (like Foot). _linear_ blends in linear light, as Kitty does on
	Linux, which makes light text on a dark background brighter.
	_linear-corrected_ blends in linear light but remaps coverage to keep the
	perceived weight of _native_ while avoiding dark fringing on coloured text,
	as Ghostty does. Unset follows *render-style*, _linear-corrected_ for
	_foot_ and _linear_ for _kitty_. Subpixel (LCD) glyphs always composite in
	_native_; over a translucent background all modes fall back to _native_.

# [colors-alt]

An alternate colour scheme, with the same keys as *[colors]*. The
_color-theme-toggle_ action switches the focused window between *[colors]* and
this table, for example between a translucent and an opaque background. Unset
entries inherit from *[colors]*. Colours that programs set through OSC escapes
are reset by the switch.

```
[colors-alt]
background = "#000000"
alpha = 1.0
```

# [cursor]

*style* = _string_
	Default cursor shape: _block_, _beam_ (or _bar_), or _underline_. An
	application may override this at runtime via DECSCUSR. Default _block_.

*blink* = _bool_
	Whether the cursor blinks by default. Default _false_.

# [tabs]

Several terminals in one window. Each tab owns a shell, a scrollback, and a
title. Background tabs keep reading their shells and are resized with the
window.

All lengths are logical pixels and scale with the output.

*enabled* = _bool_
	Whether tabs are offered. When off the bar is never drawn and the default
	tab bindings are not installed, though tab actions bound explicitly under
	*[key-bindings]* still work. Default _false_.

*hide-when-single* = _bool_
	Keep the bar hidden while a window holds one tab, so a single-tab window is
	exactly as large as it would be without tabs. Default _true_.

*position* = _top_ | _bottom_ | _left_ | _right_
	Which edge the bar occupies. Default _bottom_. A top or bottom bar is as thick
	as *height* plus a *margin* each side, and a left or right bar as thick as
	*tab-width* plus its margins. The grid loses that whole strip.

*style* = _square_ | _rounded_ | _pill_ | _underline_
	How each tab is drawn. _pill_ (the default) rounds the ends fully and
	_rounded_ uses *corner-radius*. _underline_ draws no plate at all and marks
	the active tab with a rule along the edge the grid is on.

*layout* = _fill_ | _floating_
	_fill_ (the default) divides the bar equally between the tabs, so they
	always span it. _floating_ gives each tab a fixed *tab-width* and leaves
	the rest of the strip bare. Tabs that would run off the end are not drawn.

*height* = _integer_
	A tab's height on a top/bottom bar, where the strip is this plus a *margin*
	on each side. On a left/right bar it is a tab's length under _floating_
	layout, and _fill_ ignores it. Default _26_.

*tab-width* = _integer_
	A tab's length along a top/bottom bar under _floating_ layout, and its
	width down a left/right one. As with *height*, the strip adds a *margin*
	each side. Default _180_.

*tab-padding* = _integer_
	Gap between neighboring tabs. Default _10_.

*label-padding* = _integer_
	Gap between a tab's edge and its label. Default _15_.

*margin* = _integer_
	Gap between the bar's edges and the tabs inside it, on both axes. Since the
	strip is sized around the tabs, raising this thickens the bar rather than
	thinning the tabs. Default _8_.

*corner-radius* = _integer_
	Corner rounding for the _rounded_ style, clamped to half the tab's shorter
	side. Default _20_.

*status* = _bool_
	Mark each tab with whether a command is running, the last one succeeded,
	or the last one failed. Default _true_.

	A running command is detected from the pty's foreground process group, so
	it works with any shell. Telling success from failure needs the shell to
	report exit status through OSC 133. The job check is sampled per tab on a
	slow timer, which is never armed when this is _false_.

*unread-indicator* = _string_
	Marker drawn before a tab's label for unseen output and, when *status* is
	on, for activity. Busy tabs use *[colors]* _tab-unread_, finished ones the
	palette's green, and failed ones its red. Empty disables it. Default _"●"_.

*inherit-cwd* = _bool_
	Open new tabs in the active tab's working directory, which needs the shell
	to report it via OSC 7. Default _true_.

*default-title* = _string_
	Label for a tab whose terminal has set no title. Default _"beer"_.

*number-labels* = _bool_
	Prefix each label with its 1-based index, so the _tab-N_ bindings can be
	read off the bar. Default _true_.

*cycle* = _bool_
	Wrap around at the ends when stepping to the next or previous tab. Default
	_true_.

*confirm-close* = _bool_
	Ask before closing a tab whose shell has a foreground job, the way *[main]*
	_confirm-close_ guards a window. Default _true_.

```
[tabs]
position = "left"
style = "pill"
layout = "floating"
tab-width = 180
height = 30
```

# [scrollback]

*lines* = _integer_
	Lines of history retained for the main screen. Default _10000_.

*indicator* = _bool_
	Show the current history position while scrolled back. Default _true_.

# [bell]

*visual* = _bool_
	Briefly flash the screen on the terminal bell. Default _false_.

*command* = _[argv]_
	Command run on the bell, e.g. _["paplay", "/usr/share/sounds/bell.oga"]_.
	Unset runs nothing.

*urgent* = _bool_
	Request the compositor's attention (xdg-activation) when the bell rings
	while the window is unfocused. Default _false_.

# [mouse]

*scroll-multiplier* = _float_
	Multiplier applied to the lines scrolled per wheel notch. Default _1.0_.

*alternate-scroll* = _bool_
	On the alternate screen, translate the wheel into cursor-key presses so
	full-screen programs that did not request mouse reporting (such as _less_
	and _man_) still scroll. Default _true_.

# [key-bindings]

A table of _chord_ = _action_ entries, merged over the built-in defaults. A
chord is modifiers and a key joined by _+_, e.g. _"Ctrl+Shift+C"_. An action of
_"none"_ unbinds the chord.

Recognized actions: _copy_, _paste_, _paste-primary_, _scrollback-up_,
_scrollback-down_, _scrollback-top_, _scrollback-bottom_, _search_,
_font-increase_, _font-decrease_, _font-reset_, _fullscreen_, _new-window_,
_new-tab_, _close-tab_, _tab-next_, _tab-prev_, _tab-move-left_,
_tab-move-right_, _tab-1_ ... _tab-9_, _tab-last_, _jump-prompt-up_,
_jump-prompt-down_, _pipe-command-output_, _pipe-visible_, _pipe-scrollback_,
_url-mode_, _url-copy_, _unicode-input_, _color-theme-toggle_.

_color-theme-toggle_ switches the focused window between *[colors]* and
*[colors-alt]*; it is unbound by default.

_tab-1_ through _tab-9_ activate a tab by position and do nothing when the
window holds fewer. _tab-last_ activates the final one whatever its position.

_pipe-visible_ and _pipe-scrollback_ feed the on-screen text or the whole
scrollback to the *[shell-integration]* _pipe-command_, like
_pipe-command-output_ does for the last command.

```
[key-bindings]
"Ctrl+Shift+C" = "copy"
"Ctrl+`" = "none"
```

# [mouse-bindings]

A table of _button-chord_ = _action_ entries, merged over the built-in
defaults. A chord is optional modifiers and a button joined by _+_, e.g.
_"Shift+Middle"_. Buttons are _Left_, _Middle_, and _Right_. The actions are
the same set as *[key-bindings]*. An action of _"none"_ unbinds the chord. The
left button's select/drag is a built-in gesture and is not rebindable.

The only default is _"Middle" = "paste-primary"_.

```
[mouse-bindings]
"Right" = "paste"
"Middle" = "none"
```

# [shell-integration]

Behaviour driven by *OSC 7* (cwd) and *OSC 133* (prompt) marks.

*enabled* = _bool_
	Install the built-in Bash, Zsh, or Fish hook, which reports the working
	directory and marks prompts, command output and exit codes. Default _true_.
	Arbitrary commands are never modified.

*ssh-terminfo* = _bool_
	Wrap *ssh* in Bash, Zsh, or Fish to check for the Beer terminfo entry
	before a login that requests a PTY. If the entry is missing, the wrapper
	tries to install it with *tic*(1) on the remote host. The login keeps the
	configured Beer terminal name only if the remote check confirms the entry
	is usable. Otherwise, it uses _xterm-256color_. The probe opens a separate
	connection without multiplexing. The login uses the user's SSH settings.
	Explicit remote commands that request a PTY use _xterm-256color_ without
	an install attempt. Non-PTY sessions, forwarding, and terminal names
	other than _beer_ and _beer-256color_ are left unchanged.
	Needs *enabled*. Default _false_.

*pipe-command* = _[argv]_
	Command the _pipe-command-output_ binding feeds the last command's output
	to on stdin, e.g., _["wl-copy"]_. It runs without a terminal and its output
	is discarded. Empty (the default) disables the action.

# [url]

*launch* = _[argv]_
	Launcher the URL is appended to when an _OSC 8_ hyperlink is clicked or a
	hint-mode label is chosen. Default _["xdg-open"]_.

# [notify]

*command* = _[argv]_
	Notifier for desktop notifications (_OSC 9_/_777_/_99_); the title and body
	are appended as the final two arguments. Default _["notify-send"]_.

# [security]

*osc52* = _disabled_ | _copy_ | _query_ | _enabled_
	Control clipboard access requested by terminal applications. _copy_ permits
	an application to set the system clipboard, _query_ permits it to read
	beer's cached clipboard, _enabled_ permits both, and _disabled_ permits
	neither. Default _copy_.

# [text-bindings]

A table of _chord_ = _text_ entries that send a literal string to the shell.
The text understands the escapes _\\e_, _\\n_, _\\r_, _\\t_, _\\\\_, and
_\\xNN_.

```
[text-bindings]
"Ctrl+Shift+Return" = "\\x1b\\r"
```

# SEE ALSO

_beer_(1)
