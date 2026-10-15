# The Taggart package on Amazon Linux 2023, as the Package workflow publishes
# it to ghcr.io. The build context holds each platform's unpacked package at
# packages/<arch>/taggart. Nothing runs at build time, so one platform's runner
# builds both images without emulation.
FROM amazonlinux:2023
ARG TARGETARCH
COPY packages/${TARGETARCH}/taggart /opt/taggart
ENV TAGGART_HOME=/opt/taggart \
    PATH=/opt/taggart/target/release:$PATH
WORKDIR /opt/taggart
