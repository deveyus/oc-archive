{
  self,
  optionPath,
}:
{
  pkgs,
  lib,
  ...
}:
let
  package = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
in
{
  options = lib.setAttrByPath optionPath {
    enable = lib.mkEnableOption "oc-archive conversation archive";

    package = lib.mkOption {
      type = lib.types.package;
      default = package;
      description = "The oc-archive package to install.";
    };

    # Where the archive reads its sources and writes its index. Null means
    # "not configured": the key is omitted from the generated config file and
    # the binary falls back to its own defaults.
    data_dir = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "opencode data directory. Omit for the binary default.";
    };
    pi_dir = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "pi journal directory. Omit for the binary default.";
    };
    index_dir = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "tantivy index directory. Omit for the binary default.";
    };

    # Seconds between internal sync passes inside serve-web/serve-mcp.
    sync_interval = lib.mkOption {
      type = lib.types.nullOr lib.types.int;
      default = null;
      description = "Seconds between internal sync passes. Omit for the binary default.";
    };
  };

  # JSON config file serialized from the options actually set. Keys match
  # the binary's FileConfig exactly. Null means no keys were set; the module
  # should then skip writing the file entirely rather than emit "null".
  configJSON = cfg:
    let
      set = {
        data_dir = cfg.data_dir;
        pi_dir = cfg.pi_dir;
        index_dir = cfg.index_dir;
        sync_interval = cfg.sync_interval;
      };
      setOnly = lib.filterAttrs (_: v: v != null) set;
      # Paths serialize to strings; ints must stay ints. Leave non-paths as-is.
      strSet = lib.mapAttrs (_: v: if lib.isPath v then toString v else v) setOnly;
    in
    if strSet == { } then null else builtins.toJSON strSet;
}