FROM gcr.io/oss-fuzz-base/base-builder-rust:v1@sha256:b68760c2629ebc6ebc1ac3338770e003dc915a596b71e63d446bd0effe9a90f5
COPY . $SRC/pixtuoid
WORKDIR $SRC/pixtuoid
COPY .clusterfuzzlite/build.sh $SRC/
