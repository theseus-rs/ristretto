import java.nio.*;
public class Test {
    public static void main(String[] args) {
        for (ByteBuffer bb : new ByteBuffer[]{ByteBuffer.allocate(16), ByteBuffer.allocateDirect(16)}) {
            bb.order(ByteOrder.LITTLE_ENDIAN).putInt(0x01020304);
            bb.flip();
            if (bb.get() != 4 || bb.get() != 3 || bb.get() != 2 || bb.get() != 1) throw new AssertionError("LE order");
            bb.clear();
            bb.order(ByteOrder.BIG_ENDIAN).asIntBuffer().put(0, 0x11223344);
            if (bb.getInt(0) != 0x11223344) throw new AssertionError("view");
        }
        System.out.println("API.STDLIB.NIO_BYTE_BUFFER passed");
    }
}
