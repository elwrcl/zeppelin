# Zeppelin

Zeppelin is a column-based Wayland compositor that glides like [niri](https://github.com/niri-wm/niri.git). Its core is written in x86-64 assembly, while the surrounding code is written in Rust.

**exclusively written for:** Intel Ivy Bridge (AVX, SSE4.2).
I'm not expected to run on any other machine.
Zeppelin also using my own intel_hasvk driver for rendering not upstream mesa one.

## Simple installation for [NixOS](https://nixos.org/)

```nix
# flake.nix
inputs.zeppelin = {
  url = “github:elwrcl/zeppelin”;
  inputs.nixpkgs.follows = “nixpkgs”;
};

# NixOS module
{ inputs, ... }:
{
  imports = [ inputs.zeppelin.nixosModules.default ];
  programs.zeppelin.enable = true;
}
```

## Configuration

The configuration file is `~/.config/zeppelin/config.kdl`; and uses niri's KDL syntax and is re-read when saved.
If the file does not exist, `src/default-config.kdl` is used; shortcuts are located there.

## Testing

````sh
nix develop -c cargo run --release -- -- vkcube --wsi wayland
nix develop -c cargo nextest run
nix develop -c cargo nextest run --test live --run-ignored all   # opens a window
nix develop -c cargo nextest run --test apps --run-ignored all   # ghostty, wine, noctalia... headless
nix develop -c cargo clippy --all-targets -- -D warnings

The actual screen, login, and lock are tested on a virtual machine:

```sh
nix build .#checks.x86_64-linux.{tty,session,beside} -L
```

`beside` takes half an hour.
````

## License

[MIT](LICENSE). The Share Tech Mono font is licensed under the SIL Open Font License: `assets/ShareTechMono-OFL.txt`.
