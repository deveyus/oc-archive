let
  flake = builtins.getFlake (toString ../.);
  nixpkgs = flake.inputs.nixpkgs;
  inherit (nixpkgs) lib;
  system = "x86_64-linux";

  # Both real modules declare options via imports. We evaluate each with a
  # plain evalModules and stub only the option namespaces the modules touch:
  # NixOS uses environment.{systemPackages,etc}, home-manager uses
  # home.packages and xdg.configFile. This sidesteps nixosSystem's
  # minimalModules trimming and the real home-manager framework, which are
  # harness concerns, not module correctness.
  mkEval = { module, framework, opts ? { } }:
    lib.evalModules {
      modules = [
        { _module.args = { inherit system; }; }
        framework
        module
        opts
      ];
    };

  # ---- stubs matching what nixos/module.nix writes ----
  # Namespace options must be freeform submodules so modules can declare
  # nested options under them (same as real NixOS/HM declarations).
  openAttrs = lib.types.submodule { freeformType = lib.types.attrs; };

  nixosFramework = {
    options.services = lib.mkOption { type = openAttrs; };
    options.environment = lib.mkOption {
      type = lib.types.submodule {
        freeformType = lib.types.attrs;
        options.systemPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [ ];
        };
        options.etc = lib.mkOption {
          type = lib.types.attrsOf (lib.types.submodule {
            options.text = lib.mkOption { type = lib.types.str; };
          });
          default = { };
        };
      };
    };
  };

  # ---- stubs matching what nix/home-module.nix writes ----
  homeFramework = {
    options.programs = lib.mkOption { type = openAttrs; };
    options.home = lib.mkOption {
      type = lib.types.submodule {
        freeformType = lib.types.attrs;
        options.packages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [ ];
        };
      };
    };
    options.xdg = lib.mkOption {
      type = lib.types.submodule {
        freeformType = lib.types.attrs;
        options.configFile = lib.mkOption {
          type = lib.types.attrsOf (lib.types.submodule {
            options.text = lib.mkOption { type = lib.types.str; };
          });
          default = { };
        };
      };
    };
  };

  nixosModule = flake.nixosModules.default;
  homeModule = flake.homeManagerModules.default;

  # configJSON is the serialization core shared by both modules. Test it
  # directly: empty options must serialize to null (no file), set options to
  # the exact JSON the binary's FileConfig expects.
  optionsFile = import ./options.nix {
    inherit self;
    optionPath = [ "services" "opencode-archive" ];
  };
  self = flake;
  withPkgs = f: f { pkgs = nixpkgs.legacyPackages.${system}; inherit lib; };
  cfgFor = attrs: withPkgs (f: (optionsFile f).configJSON (lib.recursiveUpdate {
    enable = true;
    package = null;
    data_dir = null;
    pi_dir = null;
    index_dir = null;
    sync_interval = null;
  } attrs));
in
rec {
  nixosEmpty = (mkEval { module = nixosModule; framework = nixosFramework; }).config;
  homeEmpty = (mkEval { module = homeModule; framework = homeFramework; }).config;

  # Enabled-with-options serializes the config file on each surface.
  nixosFull = (mkEval {
    module = nixosModule;
    framework = nixosFramework;
    opts = {
      services.opencode-archive.enable = true;
      services.opencode-archive.data_dir = "/data/opencode";
      services.opencode-archive.pi_dir = "/pi/sessions";
      services.opencode-archive.index_dir = "/idx";
      services.opencode-archive.sync_interval = 60;
    };
  }).config;
  homeFull = (mkEval {
    module = homeModule;
    framework = homeFramework;
    opts = {
      programs.opencode-archive.enable = true;
      programs.opencode-archive.data_dir = "/data/opencode";
      programs.opencode-archive.sync_interval = 45;
    };
  }).config;

  # No config file when enabled but no options set (binary defaults apply).
  nixosRetained = nixosEmpty.environment.etc."oc-archive/config.json" or "NOT WRITTEN";
  homeRetained = homeEmpty.xdg.configFile."oc-archive/config.json" or "NOT WRITTEN";

  # configJSON serialization, the contract between module and binary.
  emptyJson = cfgFor { };
  fullJson = cfgFor {
    data_dir = "/data/opencode";
    pi_dir = "/pi/sessions";
    index_dir = "/idx";
    sync_interval = 60;
  };
  partialJson = cfgFor { sync_interval = 45; };
}