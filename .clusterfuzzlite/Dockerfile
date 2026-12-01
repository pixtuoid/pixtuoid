FROM gcr.io/oss-fuzz-base/base-builder-rust:v1@sha256:354cda6dc7148d929573b70399280ca2ae7768ddd1cf9b6bca4872e5e361ec2d
COPY . $SRC/pixtuoid
WORKDIR $SRC/pixtuoid
COPY .clusterfuzzlite/build.sh $SRC/
