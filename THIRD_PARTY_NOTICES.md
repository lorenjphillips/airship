# Third-party notices

Airship's first-party Rust and Swift code is covered by the root [MIT license](LICENSE).
Third-party code, fonts and provider marks retain their own terms.

## Rust dependencies

The table covers all 193 third-party packages in the locked workspace, including
build, test and other-target dependencies. Regenerate it with
`cargo metadata --locked --format-version 1` after lockfile changes. The license
column preserves upstream declarations, including legacy slash notation.

For each target in `xtask/src/release.rs`, check
`cargo tree --locked -p airship --target TARGET -e normal,no-proc-macro`.
Counting unique third-party name/version pairs gives 84 shared packages plus
the following OS-specific dependencies. Both architectures agree within each
OS. The universal Mac release combines both Mac graphs. This measures Cargo
dependencies before linker dead-code elimination.

- macOS (97 total) adds byteorder, core-foundation-sys, darwin-libproc,
  darwin-libproc-sys, kqueue, kqueue-sys, libproc, mach2, nix 0.30.1, psutil,
  sysctl, sysinfo and thiserror 2.0.21.
- Linux GNU (87 total) adds inotify, inotify-sys and linux-raw-sys.

### CLI distribution

Publish the checksummed `LICENSES-<platform>.txt` from `cargo xtask release build`
with each executable. It collects the root MIT license and upstream license
files from the locked sources, retaining alternatives and grouping identical
texts. Preserve the complete notices, including the BSD conditions and disclaimer
for subtle, the ISC terms for rustls-webpki and Linux inotify, and the Unicode
data notice for regex-syntax's enabled Perl character classes.

- rusqlite 0.41.1 enables `libsqlite3-sys` 0.39.1's bundled SQLite 3.54.1
  (`sqlite3/sqlite3.c`). The SQLite authors disclaim copyright and offer a
  blessing. Both Rust wrappers retain their own MIT notices.
- ring 0.17.14 uses both ISC and Apache 2.0. Keep `LICENSE-other-bits`,
  `LICENSE-BoringSSL`, `third_party/fiat/LICENSE` and the once_cell polyfill
  licenses. BoringSSL's Go and Chromium support-code sections describe
  test and build infrastructure. Check individual ISC headers on upgrades.

The installer, Homebrew formula and Mac app staging currently omit the CLI
license file. Supply it with the corresponding distribution materials until
those paths carry it. Review source-level exceptions, generated data and the
linked Rust toolchain separately when preparing a release.

| Crate | Locked version | Declared license |
| --- | --- | --- |
| adler2 | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| anstyle | 1.0.14 | MIT OR Apache-2.0 |
| anyhow | 1.0.104 | MIT OR Apache-2.0 |
| arrayvec | 0.7.8 | MIT OR Apache-2.0 |
| asn1-rs | 0.7.2 | MIT OR Apache-2.0 |
| asn1-rs-derive | 0.6.0 | MIT OR Apache-2.0 |
| asn1-rs-impl | 0.2.0 | MIT/Apache-2.0 |
| autocfg | 1.5.1 | Apache-2.0 OR MIT |
| base64 | 0.22.1 | MIT OR Apache-2.0 |
| bindgen | 0.72.1 | BSD-3-Clause |
| bit-set | 0.5.3 | MIT/Apache-2.0 |
| bit-vec | 0.6.3 | MIT/Apache-2.0 |
| bit-vec | 0.9.1 | Apache-2.0 OR MIT |
| bitflags | 1.3.2 | MIT/Apache-2.0 |
| bitflags | 2.13.2 | MIT OR Apache-2.0 |
| block-buffer | 0.12.1 | MIT OR Apache-2.0 |
| byteorder | 1.5.0 | Unlicense OR MIT |
| bytes | 1.12.1 | MIT |
| cc | 1.10.0 | MIT OR Apache-2.0 |
| cexpr | 0.6.0 | Apache-2.0/MIT |
| cfg-if | 1.0.5 | MIT OR Apache-2.0 |
| cfg_aliases | 0.1.1 | MIT |
| cfg_aliases | 0.2.2 | MIT |
| clang-sys | 1.9.1 | Apache-2.0 |
| clap | 4.6.7 | MIT OR Apache-2.0 |
| clap_builder | 4.6.7 | MIT OR Apache-2.0 |
| clap_lex | 1.1.1 | MIT OR Apache-2.0 |
| const-oid | 0.10.2 | Apache-2.0 OR MIT |
| core-foundation-sys | 0.8.7 | MIT OR Apache-2.0 |
| cpufeatures | 0.3.1 | MIT OR Apache-2.0 |
| crc32fast | 1.5.3 | MIT OR Apache-2.0 |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 |
| crossterm | 0.29.0 | MIT |
| crypto-common | 0.2.2 | MIT OR Apache-2.0 |
| darwin-libproc | 0.2.0 | Apache-2.0 OR MIT |
| darwin-libproc-sys | 0.2.0 | Apache-2.0 OR MIT |
| data-encoding | 2.11.1 | MIT |
| der-parser | 10.0.0 | MIT OR Apache-2.0 |
| deranged | 0.5.9 | MIT OR Apache-2.0 |
| digest | 0.11.3 | MIT OR Apache-2.0 |
| displaydoc | 0.2.7 | MIT OR Apache-2.0 |
| document-features | 0.2.12 | MIT OR Apache-2.0 |
| downcast-rs | 1.2.1 | MIT/Apache-2.0 |
| either | 1.19.0 | MIT OR Apache-2.0 |
| enum-as-inner | 0.6.1 | MIT/Apache-2.0 |
| equivalent | 1.0.3 | Apache-2.0 OR MIT |
| errno | 0.3.14 | MIT OR Apache-2.0 |
| fallible-iterator | 0.3.0 | MIT/Apache-2.0 |
| fallible-streaming-iterator | 0.1.9 | MIT/Apache-2.0 |
| fancy-regex | 0.11.0 | MIT |
| filedescriptor | 0.8.3 | MIT |
| filetime | 0.2.29 | MIT/Apache-2.0 |
| find-msvc-tools | 0.1.15 | MIT OR Apache-2.0 |
| flate2 | 1.0.35 | MIT OR Apache-2.0 |
| foldhash | 0.2.0 | Zlib |
| getrandom | 0.2.17 | MIT OR Apache-2.0 |
| getrandom | 0.4.3 | MIT OR Apache-2.0 |
| glob | 0.3.4 | MIT OR Apache-2.0 |
| hashbrown | 0.17.1 | MIT OR Apache-2.0 |
| hashlink | 0.12.2 | MIT OR Apache-2.0 |
| heck | 0.5.0 | MIT OR Apache-2.0 |
| hybrid-array | 0.4.15 | MIT OR Apache-2.0 |
| indexmap | 2.14.2 | Apache-2.0 OR MIT |
| inotify | 0.11.5 | ISC |
| inotify-sys | 0.1.8 | ISC |
| itertools | 0.13.0 | MIT OR Apache-2.0 |
| itoa | 1.0.18 | MIT OR Apache-2.0 |
| kqueue | 1.2.1 | MIT |
| kqueue-sys | 1.1.2 | MIT |
| lazy_static | 1.5.1 | MIT OR Apache-2.0 |
| libc | 0.2.191 | MIT OR Apache-2.0 |
| libloading | 0.8.9 | ISC |
| libproc | 0.14.11 | MIT |
| libsqlite3-sys | 0.39.1 | MIT |
| linux-raw-sys | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| litrs | 1.0.1 | MIT OR Apache-2.0 |
| lock_api | 0.4.14 | MIT OR Apache-2.0 |
| log | 0.4.34 | MIT OR Apache-2.0 |
| mach2 | 0.4.3 | BSD-2-Clause OR MIT OR Apache-2.0 |
| memchr | 2.3.4 | Unlicense/MIT |
| minimal-lexical | 0.2.1 | MIT/Apache-2.0 |
| miniz_oxide | 0.8.9 | MIT OR Zlib OR Apache-2.0 |
| mio | 1.2.4 | MIT |
| nix | 0.28.0 | MIT |
| nix | 0.30.1 | MIT |
| nix | 0.31.3 | MIT |
| nom | 7.1.3 | MIT |
| notify | 8.2.1 | CC0-1.0 |
| notify-types | 2.2.0 | MIT OR Apache-2.0 |
| ntapi | 0.4.3 | Apache-2.0 OR MIT |
| num-bigint | 0.4.8 | MIT OR Apache-2.0 |
| num-conv | 0.2.2 | MIT OR Apache-2.0 |
| num-integer | 0.1.47 | MIT OR Apache-2.0 |
| num-traits | 0.2.19 | MIT OR Apache-2.0 |
| oid-registry | 0.8.1 | MIT OR Apache-2.0 |
| once_cell | 1.21.4 | MIT OR Apache-2.0 |
| parking_lot | 0.12.5 | MIT OR Apache-2.0 |
| parking_lot_core | 0.9.12 | MIT OR Apache-2.0 |
| pin-project-lite | 0.2.17 | Apache-2.0 OR MIT |
| pkg-config | 0.3.34 | MIT OR Apache-2.0 |
| plist | 1.7.0 | MIT |
| portable-pty | 0.9.0 | MIT |
| powerfmt | 0.2.1 | MIT OR Apache-2.0 |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 |
| psutil | 5.4.0 | MIT |
| quick-xml | 0.32.0 | MIT |
| quote | 1.0.47 | MIT OR Apache-2.0 |
| r-efi | 6.0.0 | MIT OR Apache-2.0 OR LGPL-2.1-or-later |
| rcgen | 0.14.10 | MIT OR Apache-2.0 |
| redox_syscall | 0.5.18 | MIT |
| regex | 1.8.4 | MIT OR Apache-2.0 |
| regex-syntax | 0.7.5 | MIT OR Apache-2.0 |
| ring | 0.17.14 | Apache-2.0 AND ISC |
| rsqlite-vfs | 0.2.0 | MIT |
| rusqlite | 0.41.1 | MIT |
| rustc-hash | 2.1.3 | Apache-2.0 OR MIT |
| rusticata-macros | 4.1.0 | MIT/Apache-2.0 |
| rustix | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| rustls | 0.23.46 | Apache-2.0 OR ISC OR MIT |
| rustls-pki-types | 1.15.1 | MIT OR Apache-2.0 |
| rustls-webpki | 0.103.16 | ISC |
| same-file | 1.0.6 | Unlicense/MIT |
| scopeguard | 1.2.0 | MIT OR Apache-2.0 |
| serde | 1.0.229 | MIT OR Apache-2.0 |
| serde_core | 1.0.229 | MIT OR Apache-2.0 |
| serde_derive | 1.0.229 | MIT OR Apache-2.0 |
| serde_json | 1.0.154 | MIT OR Apache-2.0 |
| serial2 | 0.2.39 | BSD-2-Clause OR Apache-2.0 |
| sha1 | 0.11.0 | MIT OR Apache-2.0 |
| sha2 | 0.11.1 | MIT OR Apache-2.0 |
| shared_library | 0.1.9 | Apache-2.0/MIT |
| shell-words | 1.1.1 | MIT/Apache-2.0 |
| shlex | 1.3.0 | MIT OR Apache-2.0 |
| shlex | 2.0.1 | MIT OR Apache-2.0 |
| signal-hook | 0.3.18 | Apache-2.0/MIT |
| signal-hook-registry | 1.4.8 | MIT OR Apache-2.0 |
| smallvec | 1.16.4 | MIT OR Apache-2.0 |
| socket2 | 0.6.5 | MIT OR Apache-2.0 |
| sqlite-wasm-rs | 0.6.2 | MIT |
| subtle | 2.6.1 | BSD-3-Clause |
| syn | 2.0.119 | MIT OR Apache-2.0 |
| syn | 3.0.9 | MIT OR Apache-2.0 |
| synstructure | 0.13.2 | MIT |
| sysctl | 0.7.1 | MIT |
| sysinfo | 0.30.13 | MIT |
| tar | 0.4.43 | MIT OR Apache-2.0 |
| thiserror | 1.0.69 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| thiserror-impl | 1.0.69 | MIT OR Apache-2.0 |
| thiserror-impl | 2.0.21 | MIT OR Apache-2.0 |
| time | 0.3.55 | MIT OR Apache-2.0 |
| time-core | 0.1.9 | MIT OR Apache-2.0 |
| time-macros | 0.2.32 | MIT OR Apache-2.0 |
| tokio | 1.54.1 | MIT |
| tokio-macros | 2.7.2 | MIT |
| tokio-rustls | 0.26.6 | MIT OR Apache-2.0 |
| typenum | 1.20.1 | MIT OR Apache-2.0 |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| unicode-segmentation | 1.12.0 | MIT OR Apache-2.0 |
| unicode-width | 0.2.3 | MIT OR Apache-2.0 |
| untrusted | 0.9.0 | ISC |
| utf8parse | 0.2.2 | Apache-2.0 OR MIT |
| vcpkg | 0.2.15 | MIT/Apache-2.0 |
| vt100-ctt | 0.17.1 | MIT |
| vte | 0.13.1 | Apache-2.0 OR MIT |
| vte_generate_state_changes | 0.1.2 | Apache-2.0 OR MIT |
| walkdir | 2.5.0 | Unlicense/MIT |
| wasi | 0.11.1+wasi-snapshot-preview1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| winapi | 0.3.9 | MIT/Apache-2.0 |
| winapi-i686-pc-windows-gnu | 0.4.0 | MIT/Apache-2.0 |
| winapi-util | 0.1.11 | Unlicense OR MIT |
| winapi-x86_64-pc-windows-gnu | 0.4.0 | MIT/Apache-2.0 |
| windows | 0.52.0 | MIT OR Apache-2.0 |
| windows-core | 0.52.0 | MIT OR Apache-2.0 |
| windows-link | 0.2.1 | MIT OR Apache-2.0 |
| windows-sys | 0.52.0 | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 |
| windows-targets | 0.52.6 | MIT OR Apache-2.0 |
| windows_aarch64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_aarch64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_i686_msvc | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnu | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_gnullvm | 0.52.6 | MIT OR Apache-2.0 |
| windows_x86_64_msvc | 0.52.6 | MIT OR Apache-2.0 |
| winreg | 0.10.1 | MIT |
| x509-parser | 0.18.1 | MIT OR Apache-2.0 |
| xattr | 1.7.0 | MIT OR Apache-2.0 |
| yasna | 0.6.0 | MIT OR Apache-2.0 |
| zeroize | 1.9.1 | Apache-2.0 OR MIT |
| zip | 0.6.6 | MIT |
| zmij | 1.0.23 | MIT |

## Swift packages and terminal engine

The macOS app's `app/Package.resolved` pins:

| Package | Version | Revision | License |
| --- | --- | --- | --- |
| [libghostty-spm](https://github.com/Lakr233/libghostty-spm) | 1.6.20260922 | `b7f888e3baf8585ea9d590ab1a45b49475e00d1c` | MIT |
| [MSDisplayLink](https://github.com/Lakr233/MSDisplayLink) | 2.2.0 | `87eb0af130744c8cbe2e31b6e1a5bcd659f1c220` | MIT |

The pinned wrapper identifies Ghostty revision
`3c47ca159368eb4a860ffe5333abdf4a85b2767b` in `Ghostty.ref` and downloads the
`upstream.3c47ca159368-2` `GhosttyKit.xcframework.zip` binary artifact, with SHA-256
`804d4c92cad153eb8d85ed86f4c98ca587e90ff47ac0a62c846c985ece02a9c3`.
The wrapper applies its [Ghostty patches](https://github.com/Lakr233/libghostty-spm/tree/b7f888e3baf8585ea9d590ab1a45b49475e00d1c/Patches/ghostty).
Both macOS slices of `libghostty.a` contain FreeType, libpng, zlib, Oniguruma,
simdutf, Highway, libintl, stb and Wuffs. Both contain byte matches for the
regular and italic variable JetBrains Mono 2.304 fonts and
`SymbolsNerdFont-Regular.ttf` from Nerd Fonts 3.4.0. The vendored simdutf
header reports 9.0.0 despite the Zig package manifest saying 5.2.8.

The app bundles the [source and mark inventory](app/Resources/THIRD_PARTY_NOTICES.txt)
and [terminal licenses](app/Resources/Terminal-Licenses.txt) shown in About.
GhosttyTerminal copies terminfo and shell integration, including
`LICENSE-bash-preexec.md`. Airship does not depend on the GhosttyTheme target.

Before distributing binaries, check the following items.

- The arm64 Mac test executable defines `__libintl_locale_name_canonicalize`
  and `_libintl_bindtextdomain` without a dynamic libintl dependency. Check the
  unstripped release executable with `nm` and `otool -L`. For static linkage, address GNU gettext
  0.24 [LGPL 2.1 §6](https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html)
  obligations, including corresponding source and a way to relink. The
  notices alone do not provide those materials. Keep the linked MPL 2.0
  source for z2d available and supply any changes to covered files.
- Resolve glyph rights separately. The [Nerd Fonts 3.4.0 audit](https://github.com/ryanoasis/nerd-fonts/blob/v3.4.0/license-audit.md)
  lists Font Logos as unlicensed despite the Symbols Only package's MIT file.
- Supply the bundled CLI's applicable Rust and native notices described above.

`ios/Package.swift` declares no external Swift package dependencies.

## Fonts, icons and provider marks

[Manrope](https://github.com/googlefonts/manrope) is vendored at
`app/Icon/Fonts/manrope-latin-variable.woff2` under the SIL Open Font License 1.1.
Its copyright and full license are preserved in
[Manrope-OFL.txt](app/Icon/Fonts/Manrope-OFL.txt) and in
`brand/airship-brand-kit.zip`. The wordmark uses outlined Manrope glyphs; the
brand kit contains rendered assets rather than a redistributed font binary.

The Formation icon geometry is maintained in `app/Icon/Mark.swift` and exported
to the macOS, iOS and `brand/` assets. See [brand/README.md](brand/README.md) for
sources and usage. Helvetica/Arial references in the social-card SVG name system
fonts; those font binaries are not vendored here.

The OpenAI, Google Antigravity and Anthropic marks in
`app/Resources/ProviderLogoSources/` and
`app/Sources/Airship/ProviderLogos/` belong to their respective owners. They are
used to identify providers and are not relicensed under Airship's MIT license.
Confirm permitted commercial use and template recoloring with each provider.
Sources and guidelines are recorded in the
[provider-mark inventory](app/Resources/ProviderLogoSources/README.md).
