#ifndef MINSTREL_PLAYBACK_BOOTSTRAP_H
#define MINSTREL_PLAYBACK_BOOTSTRAP_H

#include <jni.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Call on the serialized owner thread, using a fresh playback receiver. */
jint JNICALL minstrel_bind_playback_receiver(JNIEnv *env, jobject receiver);
jint JNICALL minstrel_bootstrap_bind_receiver(JNIEnv *env, jclass bootstrap_class, jobject receiver);

#ifdef __cplusplus
}
#endif

#endif
