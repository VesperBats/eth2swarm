# Where the fonts come from

Each file is the variable latin subset (`files/<name>-latin-wght-normal.woff2`) of a
fontsource npm package, taken unchanged on 2026-12-15, and the `LICENSE` of the same
package as `<name>-OFL.txt` (SIL Open Font License 1.1). `style.css` loads them;
`build.sh` ships them, with the license texts, under `v/<version>/fonts/`. This file
does not ship.

| File | Package | Version | SHA-256 |
|---|---|---|---|
| `geist.woff2` | `@fontsource-variable/geist` | 5.3.1 | `19f9c92546aa300c312235e3125af1b81394d8db9a4bc4a425cd5b641d2d54e1` |
| `jetbrains-mono.woff2` | `@fontsource-variable/jetbrains-mono` | 5.3.1 | `18be452724bfdc236c074ca94a249a7f41a86752c7d04ab258ce9ed5651f6a7e` |
| `vend-sans.woff2` | `@fontsource-variable/vend-sans` | 5.3.1 | `5a6111f380889140f8f4b5d13f6dd1d339a53d1634561fb39bd39a9a70005f9c` |

To check one: `npm pack @fontsource-variable/geist@5.3.1`, unpack it, and compare
`sha256sum package/files/geist-latin-wght-normal.woff2` with the table.
