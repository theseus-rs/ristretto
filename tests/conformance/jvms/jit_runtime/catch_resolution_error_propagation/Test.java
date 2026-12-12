import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.IOException;

public class Test {
    public interface Driver {
        int run(boolean doThrow);
    }

    // Build a package-private `p1/SecretEx extends java/lang/RuntimeException` classfile.
    private static byte[] buildSecretExClass() throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(baos);
        out.writeInt(0xCAFEBABE);
        out.writeShort(0);
        out.writeShort(52); // Java 8
        // Constant pool (count = 5 -> entries 1..4)
        out.writeShort(5);
        // #1: Utf8 "p1/SecretEx"
        out.writeByte(1); out.writeUTF("p1/SecretEx");
        // #2: Class #1
        out.writeByte(7); out.writeShort(1);
        // #3: Utf8 "java/lang/RuntimeException"
        out.writeByte(1); out.writeUTF("java/lang/RuntimeException");
        // #4: Class #3
        out.writeByte(7); out.writeShort(3);

        // access_flags = ACC_SUPER only (package-private, NOT ACC_PUBLIC!)
        out.writeShort(0x0020);
        out.writeShort(2); // this_class
        out.writeShort(4); // super_class
        out.writeShort(0); // interfaces
        out.writeShort(0); // fields
        out.writeShort(0); // methods
        out.writeShort(0); // attributes
        out.flush();
        return baos.toByteArray();
    }

    // Build a public `p2/Runner implements Test$Driver` whose `run(boolean)` throws
    // IllegalStateException inside try { ... } catch (p1/SecretEx e) { return 2; } catch (Throwable t) { return 3; }
    private static byte[] buildRunnerClass() throws IOException {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        DataOutputStream out = new DataOutputStream(baos);
        out.writeInt(0xCAFEBABE);
        out.writeShort(0);
        out.writeShort(49); // Java 5
        out.writeShort(21); // entries 1..20
        // #1: Utf8 "p2/Runner"
        out.writeByte(1); out.writeUTF("p2/Runner");
        // #2: Class #1
        out.writeByte(7); out.writeShort(1);
        // #3: Utf8 "java/lang/Object"
        out.writeByte(1); out.writeUTF("java/lang/Object");
        // #4: Class #3
        out.writeByte(7); out.writeShort(3);
        // #5: Utf8 "Test$Driver"
        out.writeByte(1); out.writeUTF("Test$Driver");
        // #6: Class #5
        out.writeByte(7); out.writeShort(5);
        // #7: Utf8 "<init>"
        out.writeByte(1); out.writeUTF("<init>");
        // #8: Utf8 "()V"
        out.writeByte(1); out.writeUTF("()V");
        // #9: NameAndType #7:#8
        out.writeByte(12); out.writeShort(7); out.writeShort(8);
        // #10: Methodref #4.#9 (Object.<init>)
        out.writeByte(10); out.writeShort(4); out.writeShort(9);
        // #11: Utf8 "Code"
        out.writeByte(1); out.writeUTF("Code");
        // #12: Utf8 "run"
        out.writeByte(1); out.writeUTF("run");
        // #13: Utf8 "(Z)I"
        out.writeByte(1); out.writeUTF("(Z)I");
        // #14: Utf8 "java/lang/IllegalStateException"
        out.writeByte(1); out.writeUTF("java/lang/IllegalStateException");
        // #15: Class #14
        out.writeByte(7); out.writeShort(14);
        // #16: Methodref #15.#9 (IllegalStateException.<init>)
        out.writeByte(10); out.writeShort(15); out.writeShort(9);
        // #17: Utf8 "p1/SecretEx"
        out.writeByte(1); out.writeUTF("p1/SecretEx");
        // #18: Class #17
        out.writeByte(7); out.writeShort(17);
        // #19: Utf8 "java/lang/Throwable"
        out.writeByte(1); out.writeUTF("java/lang/Throwable");
        // #20: Class #19
        out.writeByte(7); out.writeShort(19);

        out.writeShort(0x0021); // ACC_PUBLIC | ACC_SUPER
        out.writeShort(2); // this_class
        out.writeShort(4); // super_class
        out.writeShort(1); // 1 interface
        out.writeShort(6); // Test$Driver
        out.writeShort(0); // 0 fields
        out.writeShort(2); // 2 methods: <init> and run

        // Method 1: public <init>()V
        out.writeShort(0x0001);
        out.writeShort(7);
        out.writeShort(8);
        out.writeShort(1); // 1 attribute: Code
        out.writeShort(11);
        byte[] initCode = new byte[] {
            0x2a,             // aload_0
            (byte) 0xb7, 0, 10, // invokespecial Object.<init>
            (byte) 0xb1       // return
        };
        out.writeInt(12 + initCode.length);
        out.writeShort(1); // max_stack
        out.writeShort(1); // max_locals
        out.writeInt(initCode.length);
        out.write(initCode);
        out.writeShort(0); // exception_table
        out.writeShort(0); // code attributes

        // Method 2: public run(Z)I
        //  0: iload_1
        //  1: ifeq 12 (+11)
        //  4: new #15
        //  7: dup
        //  8: invokespecial #16
        // 11: athrow
        // 12: iconst_1
        // 13: ireturn
        // 14: pop         (handler 0: p1/SecretEx)
        // 15: iconst_2
        // 16: ireturn
        // 17: pop         (handler 1: java/lang/Throwable)
        // 18: iconst_3
        // 19: ireturn
        out.writeShort(0x0001);
        out.writeShort(12);
        out.writeShort(13);
        out.writeShort(1); // 1 attribute: Code
        out.writeShort(11);
        byte[] runCode = new byte[] {
            0x1b,               // 0: iload_1
            (byte) 0x99, 0, 11, // 1: ifeq 12
            (byte) 0xbb, 0, 15, // 4: new #15
            0x59,               // 7: dup
            (byte) 0xb7, 0, 16, // 8: invokespecial #16
            (byte) 0xbf,        // 11: athrow
            0x04,               // 12: iconst_1
            (byte) 0xac,        // 13: ireturn
            0x57,               // 14: pop
            0x05,               // 15: iconst_2
            (byte) 0xac,        // 16: ireturn
            0x57,               // 17: pop
            0x06,               // 18: iconst_3
            (byte) 0xac         // 19: ireturn
        };
        // 2 exception table entries = 16 bytes
        out.writeInt(12 + runCode.length + 16);
        out.writeShort(2); // max_stack
        out.writeShort(2); // max_locals
        out.writeInt(runCode.length);
        out.write(runCode);
        out.writeShort(2); // 2 exception handlers
        // Handler 0: [0, 12) -> 14, catch p1/SecretEx (#18)
        out.writeShort(0); out.writeShort(12); out.writeShort(14); out.writeShort(18);
        // Handler 1: [0, 12) -> 17, catch java/lang/Throwable (#20)
        out.writeShort(0); out.writeShort(12); out.writeShort(17); out.writeShort(20);
        out.writeShort(0); // code attributes

        out.writeShort(0); // class attributes
        out.flush();
        return baos.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        final byte[] secretBytes = buildSecretExClass();
        final byte[] runnerBytes = buildRunnerClass();
        ClassLoader loader = new ClassLoader(Test.class.getClassLoader()) {
            @Override
            protected Class<?> findClass(String name) throws ClassNotFoundException {
                if ("p1.SecretEx".equals(name)) {
                    return defineClass(name, secretBytes, 0, secretBytes.length);
                }
                if ("p2.Runner".equals(name)) {
                    return defineClass(name, runnerBytes, 0, runnerBytes.length);
                }
                throw new ClassNotFoundException(name);
            }
        };

        Driver driver = (Driver) loader.loadClass("p2.Runner").getDeclaredConstructor().newInstance();
        int sum = 0;
        for (int i = 0; i < 5000; i++) {
            sum += driver.run(false);
        }
        int iaeCount = 0;
        for (int i = 0; i < 20; i++) {
            try {
                int unexpected = driver.run(true);
                throw new AssertionError("expected IllegalAccessError, returned " + unexpected);
            } catch (IllegalAccessError expected) {
                iaeCount++;
            }
        }
        System.out.println("WARMUP:" + sum + " IAE:" + iaeCount);
    }
}
