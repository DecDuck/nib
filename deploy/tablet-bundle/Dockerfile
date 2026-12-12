# The nib build that setup commands install on a tablet, as an image for the
# Helm chart (server.tabletBundle.image): its init container copies the bundle
# to where nib-server reads it (NIB_TABLET_BUNDLE).
#
#   scripts/tablet/build.sh                 # makes target/nib-tablet-bundle.tar.gz
#   docker build -f deploy/tablet-bundle/Dockerfile -t <registry>/nib-tablet-bundle:<tag> target
#
# The context is the directory with nib-tablet-bundle.tar.gz in it.
FROM busybox:1.37
COPY nib-tablet-bundle.tar.gz /bundle/nib-tablet-bundle.tar.gz
USER 65532:65532
