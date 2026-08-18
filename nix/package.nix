{ lib, pkg-config, rustPlatform, openssl, zstd }:

rustPlatform.buildRustPackage {
  pname = "oc-archive";
  version = "0.1.0";

  src = lib.cleanSourceWith {
    filter = path: type: ! (type == "directory" && baseNameOf path == "target");
    src = ../.;
  };

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [ pkg-config ];

  buildInputs = [ openssl zstd ];

  meta = with lib; {
    description = "Tantivy BM25 archive and browse interface over opencode and pi conversation transcripts";
    homepage = "https://github.com/serafina/opencode-archive";
    license = licenses.lgpl3Plus;
    platforms = platforms.linux;
    mainProgram = "oc-archive";
  };
}