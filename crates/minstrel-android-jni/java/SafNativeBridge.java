final class SafNativeBridge {
    native int nativeAdmitSelectedSaf(
        long expectedOwner, byte[] selectedBytes, String contentUri,
        String displayName, long reportedBytes, String observedSha256Hex,
        String expectedSha256Hex, long[] electedOwner
    );
    native int nativeFocusChanged(long expectedOwner, int focus);
    native int nativeStartOrReopenStream(long expectedOwner);
    native int nativeStopStream(long expectedOwner);
    native int nativeCloseOwner();
}
