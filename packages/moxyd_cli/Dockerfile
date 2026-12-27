# The release workflow puts the binaries into `dist`, so that the image has the
# same ones as the release: `dist/amd64/moxyd` and `dist/arm64/moxyd`.
# The context is the root of the repository.
FROM gcr.io/distroless/cc-debian13:nonroot

ARG TARGETARCH
COPY --chmod=755 dist/${TARGETARCH}/moxyd /usr/local/bin/moxyd

ENV MOXYD_CONFIG=/etc/moxyd/moxyd.yaml
HEALTHCHECK --start-period=30s CMD ["moxyd", "ping"]
ENTRYPOINT ["moxyd"]
CMD ["serve"]
