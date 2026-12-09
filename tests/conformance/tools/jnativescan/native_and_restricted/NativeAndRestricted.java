import java.lang.foreign.MemorySegment;

public class NativeAndRestricted {
    public native void nativeOp();

    public MemorySegment callRestricted(MemorySegment seg) {
        System.loadLibrary("demo");
        return seg.reinterpret(16);
    }
}
