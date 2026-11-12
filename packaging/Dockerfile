# The Taggart package on Amazon Linux 2023, as the Package workflow publishes
# it to ghcr.io. The build context holds each platform's unpacked package at
# packages/<arch>/taggart. Nothing runs at build time, so one platform's runner
# builds both images without emulation.
FROM amazonlinux:2023 AS package
ARG TARGETARCH
COPY packages/${TARGETARCH}/taggart /opt/taggart
ENV TAGGART_HOME=/opt/taggart \
    PATH=/opt/taggart/target/release:$PATH
WORKDIR /opt/taggart

# The hosted service (`--target hub`), as the Package workflow pushes it to
# ECR: taggart-hub serving its stores from /data, each replicated by the
# pinned Litestream. The context also holds hub/litestream/<arch>/litestream
# and an empty hub/empty, which packaging/fetch-litestream.sh makes. taggartd
# writes its compiled-law and source caches under the package's target/, so
# those two are the hub user's too.
FROM package AS hub
ARG TARGETARCH
COPY hub/litestream/${TARGETARCH}/litestream /usr/local/bin/litestream
COPY --chown=10001:10001 hub/empty /data
COPY --chown=10001:10001 hub/empty /opt/taggart/target/law-cache
COPY --chown=10001:10001 hub/empty /opt/taggart/target/source-cache
ENV HOME=/data \
    TAGGART_HUB_DATA=/data \
    TAGGART_HUB_ROOT=/opt/taggart \
    TAGGART_HUB_PREBUILT=1 \
    LITESTREAM=/usr/local/bin/litestream
USER 10001:10001
EXPOSE 3000
ENTRYPOINT ["taggart-hub"]

# The default target stays the package image.
FROM package
