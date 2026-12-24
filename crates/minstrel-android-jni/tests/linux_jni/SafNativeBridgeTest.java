import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.concurrent.atomic.AtomicInteger;

public final class SafNativeBridgeTest {
    private static native int bindFake(Object receiver);
    private static final int OK = 0;
    private static final int STALE_OWNER = 1;
    private static final int INVALID_INPUT = 2;
    private static final int NOT_READY = 3;
    private static final String DIGEST = "2ecaf5ac3f511e742a90bbcc6055851281edbf19aeee76ecf22b5a02b18a465e";

    private static final class WrongBridge {
        static native int nativeAdmitSelectedSaf(long owner, byte[] bytes, String uri,
            String name, long length, String observed, String expected, long[] elected);
    }

    private static void check(int expected, int actual) {
        if (expected != actual) {
            throw new AssertionError("expected " + expected + ", got " + actual);
        }
    }

    private static int select(SafNativeBridge bridge, long owner, byte[] body, long[] elected) {
        return bridge.nativeAdmitSelectedSaf(owner, body, "content://generated.lab/three-tempos.sasplay",
                "three-tempos.sasplay", body.length, DIGEST, DIGEST, elected);
    }

    public static void main(String[] args) throws Exception {
        System.load(args[0]);
        try {
            bindFake(new WrongBridge());
            throw new AssertionError("static declaration registered as an instance method");
        } catch (RuntimeException | NoSuchMethodError expected) {
            System.out.println("wrong Java declaration refused");
        }

        SafNativeBridge bridge = new SafNativeBridge();
        check(OK, bindFake(bridge));
        check(NOT_READY, bindFake(new SafNativeBridge()));
        byte[] body = Files.readAllBytes(Paths.get(args[1]));
        long[] owner = {-1};
        check(INVALID_INPUT, select(bridge, 0, body, new long[0]));
        check(STALE_OWNER, select(bridge, 9, body, owner));
        if (owner[0] != -1) throw new AssertionError("ineligible caller changed owner output");
        check(OK, select(bridge, 0, body, owner));
        if (owner[0] == 0) throw new AssertionError("selection produced no owner");

        check(STALE_OWNER, bridge.nativeStartOrReopenStream(owner[0] + 1));
        check(STALE_OWNER, bridge.nativeStopStream(owner[0] + 1));
        check(STALE_OWNER, new SafNativeBridge().nativeStopStream(owner[0]));
        AtomicInteger otherThread = new AtomicInteger(-1);
        Thread worker = new Thread(() -> otherThread.set(bridge.nativeStopStream(owner[0])));
        worker.start();
        worker.join();
        check(STALE_OWNER, otherThread.get());

        byte[] changed = body.clone();
        changed[100] ^= 1;
        long originalOwner = owner[0];
        check(INVALID_INPUT, select(bridge, originalOwner, changed, owner));
        if (originalOwner != owner[0]) throw new AssertionError("invalid song replaced owner");

        check(NOT_READY, bridge.nativeStartOrReopenStream(owner[0]));
        check(OK, bridge.nativeFocusChanged(owner[0], 0));
        check(OK, bridge.nativeStartOrReopenStream(owner[0]));
        check(STALE_OWNER, bridge.nativeStopStream(owner[0] + 1));
        check(NOT_READY, bridge.nativeStartOrReopenStream(owner[0]));
        check(OK, bridge.nativeStopStream(owner[0]));
        check(OK, bridge.nativeStartOrReopenStream(owner[0]));
        check(OK, bridge.nativeCloseOwner());
        check(STALE_OWNER, bridge.nativeStopStream(owner[0]));
        System.out.println("exact JNI table, receiver scope, owner refusal, and fake start/stop/reopen passed");
    }
}
