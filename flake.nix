{
  description = "oc-archive: tantivy BM25 archive over opencode and pi conversation transcripts";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    systems.url = "github:nix-systems/default";
  };

  outputs =
    { self, nixpkgs, systems }:
    let
      forEachSystem = nixpkgs.lib.genAttrs (import systems);
    in
    {
      packages = forEachSystem (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.callPackage ./nix/package.nix { };
          oc-archive = self.packages.${system}.default;
        }
      );

      # NixOS module: services.opencode-archive. Installs the binary and
      # writes /etc/oc-archive/config.json from the configured keys.
      nixosModules = {
        default = import ./nix/module.nix self;
        opencode-archive = import ./nix/module.nix self;
      };

      # home-manager modules: programs.opencode-archive. Installs the binary
      # and writes ~/.config/oc-archive/config.json per user.
      homeManagerModules = {
        default = import ./nix/home-module.nix self;
        opencode-archive = import ./nix/home-module.nix self;
      };
      homeModules = self.homeManagerModules;

      devShells = forEachSystem (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
              gcc
              pkg-config
            ];
          };
        }
      );

      checks = forEachSystem (
        system: {
          default = self.packages.${system}.default;
        }
      );

      formatter = forEachSystem (
        system: nixpkgs.legacyPackages.${system}.nixfmt
      );
    };
}