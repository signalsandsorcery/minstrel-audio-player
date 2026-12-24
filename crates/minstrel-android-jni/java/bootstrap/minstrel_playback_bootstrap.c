#include "minstrel_playback_bootstrap.h"

/* Register this thunk on the actual app-owned bootstrap class as nativeBindReceiver.
 * The app installation supplies the class and receiver type. */
jint JNICALL minstrel_bootstrap_bind_receiver(JNIEnv *env, jclass bootstrap_class, jobject receiver)
{
    (void) bootstrap_class;
    return minstrel_bind_playback_receiver(env, receiver);
}
