FROM gcr.io/oss-fuzz-base/base-builder-rust:v1@sha256:d1be371c4cfc63cb13da67c661c551f84817db1e0dca6508818edd180843de60
COPY . $SRC/pixtuoid
WORKDIR $SRC/pixtuoid
COPY .clusterfuzzlite/build.sh $SRC/
