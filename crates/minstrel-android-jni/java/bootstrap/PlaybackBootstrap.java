final class PlaybackBootstrap {
    private PlaybackBootstrap() {}

    private static native int nativeBindReceiver(Object receiver);

    static int bind(SafNativeBridge receiver) {
        return nativeBindReceiver(receiver);
    }
}
