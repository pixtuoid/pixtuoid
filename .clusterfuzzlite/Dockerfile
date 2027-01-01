FROM gcr.io/oss-fuzz-base/base-builder-rust:v1@sha256:b8b9f2da8f7e1a987ab1360e952c0a15caf63e028aa5603a6c335acce298a406
COPY . $SRC/pixtuoid
WORKDIR $SRC/pixtuoid
COPY .clusterfuzzlite/build.sh $SRC/
