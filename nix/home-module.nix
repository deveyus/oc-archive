self:
{ config, pkgs, lib, ... }:
let
  cfgPath = [
    "programs"
    "opencode-archive"
  ];
  opt = (import ./options.nix {
    inherit self;
    optionPath = cfgPath;
  }) {
    inherit config pkgs lib;
  };
  cfg = lib.attrByPath cfgPath { } config;
in
{
  imports = [ { options = opt.options; } ];

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    # ~/.config/oc-archive/config.json. This is the highest-precedence user
    # config candidate in the binary's search order, above /etc. Skipped when
    # no keys are set so the binary defaults apply unchanged.
    xdg.configFile."oc-archive/config.json" = lib.mkIf (opt.configJSON cfg != null) {
      text = opt.configJSON cfg;
    };
  };
}