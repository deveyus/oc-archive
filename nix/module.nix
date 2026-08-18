self:
{ config, pkgs, lib, ... }:
let
  cfgPath = [
    "services"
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
    environment.systemPackages = [ cfg.package ];

    # /etc/oc-archive/config.json is the system-wide candidate in the
    # binary's search order. A per-user file under ~/.config wins over it.
    # Written only when at least one key is set, so the binary's own defaults
    # apply unchanged when nothing is configured.
    environment.etc."oc-archive/config.json" = lib.mkIf (opt.configJSON cfg != null) {
      text = opt.configJSON cfg;
    };
  };
}