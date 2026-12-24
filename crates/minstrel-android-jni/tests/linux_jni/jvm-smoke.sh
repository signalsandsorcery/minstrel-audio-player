#!/usr/bin/bash
set -eu
classes=${1:?directory containing the Java classes}
library=${2:?host-verification JNI library}
song=${3:?exact generated Three Tempos archive}
jdk=${JAVA_HOME:?Java 8 JDK root}
test "$(sha256sum "$song" | cut -d' ' -f1)" = 2ecaf5ac3f511e742a90bbcc6055851281edbf19aeee76ecf22b5a02b18a465e
exec bwrap --unshare-all --die-with-parent --new-session --clearenv \
  --ro-bind /usr /usr --ro-bind /lib /lib --ro-bind /lib64 /lib64 \
  --proc /proc --dev /dev --tmpfs /tmp \
  --ro-bind "$jdk" /jdk --ro-bind "$classes" /classes \
  --ro-bind "$library" /minstrel-jni.so --ro-bind "$song" /three-tempos.sasplay \
  --setenv HOME /tmp /jdk/bin/java -Xcheck:jni -XX:-UsePerfData -cp /classes SafNativeBridgeTest \
  /minstrel-jni.so /three-tempos.sasplay
