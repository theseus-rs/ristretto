import java.lang.invoke.*;
import java.nio.*;

public class Test {
    public static void main(String[] args) {
        ByteBuffer buffer = ByteBuffer.allocateDirect(8).order(ByteOrder.BIG_ENDIAN);
        VarHandle view = MethodHandles.byteBufferViewVarHandle(int[].class, buffer.order()).withInvokeExactBehavior();
        view.set(buffer, 0, 19);
        try {
            view.set(buffer, 0L, 21);
            throw new AssertionError("accepted an inexact descriptor");
        } catch (WrongMethodTypeException expected) {}
        if ((int) view.get(buffer, 0) != 19 || buffer.getInt(0) != 19) throw new AssertionError("buffer");
        System.out.println("Exact buffer descriptor passed");
    }
}
