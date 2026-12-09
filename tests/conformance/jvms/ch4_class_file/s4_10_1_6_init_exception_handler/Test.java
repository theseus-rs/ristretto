import java.io.ByteArrayOutputStream;
import support.ClassBuilder;
import support.CodeBuilder;

public class Test {
    static final class ByteLoader extends ClassLoader {
        ByteLoader(ClassLoader parent) {
            super(parent);
        }

        Class<?> define(String name, byte[] bytes) {
            return defineClass(name, bytes, 0, bytes.length);
        }
    }

    private static byte[] fullFrame(int offsetDelta, byte[] locals, int numLocals, byte[] stack, int numStack) {
        ByteArrayOutputStream smt = new ByteArrayOutputStream();
        ClassBuilder.writeU2(smt, 1); // 1 entry
        smt.write(255); // full_frame
        ClassBuilder.writeU2(smt, offsetDelta);
        ClassBuilder.writeU2(smt, numLocals);
        smt.write(locals, 0, locals.length);
        ClassBuilder.writeU2(smt, numStack);
        smt.write(stack, 0, stack.length);
        return smt.toByteArray();
    }

    private static byte[] objectVar(int classCpIdx) {
        return new byte[] { 7, (byte) ((classCpIdx >>> 8) & 0xFF), (byte) (classCpIdx & 0xFF) };
    }

    private static String instantiate(String name, byte[] bytes) {
        try {
            ByteLoader loader = new ByteLoader(Test.class.getClassLoader());
            Class<?> cls = loader.define(name, bytes);
            cls.getDeclaredConstructor().newInstance();
            return "OK";
        } catch (Throwable t) {
            return t.getClass().getName();
        }
    }

    public static void main(String[] args) {
        // 1. v50 (inference): try { super(); } catch (Throwable t) { throw t; } -> OK
        byte[] v50SuperRethrow = ClassBuilder.of("InitV50SuperRethrow")
                .version(50, 0)
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
                    CodeBuilder.Label s = c.newLabel();
                    CodeBuilder.Label e = c.newLabel();
                    CodeBuilder.Label h = c.newLabel();
                    c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
                    c.label(h).athrow();
                    c.tryCatch(s, e, h, "java/lang/Throwable");
                })
                .build();
        System.out.println("V50_SUPER_RETHROW:" + instantiate("InitV50SuperRethrow", v50SuperRethrow));

        // 2. v50 (inference): try { super(); } catch (Throwable t) { return; } -> VerifyError
        byte[] v50SuperReturn = ClassBuilder.of("InitV50SuperReturn")
                .version(50, 0)
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
                    CodeBuilder.Label s = c.newLabel();
                    CodeBuilder.Label e = c.newLabel();
                    CodeBuilder.Label h = c.newLabel();
                    c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
                    c.label(h).pop().returnVoid();
                    c.tryCatch(s, e, h, "java/lang/Throwable");
                })
                .build();
        System.out.println("V50_SUPER_RETURN:" + instantiate("InitV50SuperReturn", v50SuperReturn));

        // 3. v50 (inference): try { super(); } catch (Throwable t) { super(); return; } -> VerifyError
        byte[] v50DoubleSuper = ClassBuilder.of("InitV50DoubleSuper")
                .version(50, 0)
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
                    CodeBuilder.Label s = c.newLabel();
                    CodeBuilder.Label e = c.newLabel();
                    CodeBuilder.Label h = c.newLabel();
                    c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
                    c.label(h).pop().aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
                    c.tryCatch(s, e, h, "java/lang/Throwable");
                })
                .build();
        System.out.println("V50_DOUBLE_SUPER:" + instantiate("InitV50DoubleSuper", v50DoubleSuper));

        // 4. v52: pre-super try { nop; } catch (Throwable) { throw t; } with locals=[UninitializedThis] -> OK
        ClassBuilder b4 = ClassBuilder.of("InitV52PreSuperRethrow").version(52, 0);
        int throwableCp4 = b4.cp().classInfo("java/lang/Throwable");
        b4.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).nop().label(e);
            c.aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
            c.label(h).athrow();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(6, new byte[] { 6 }, 1, objectVar(throwableCp4), 1));
        });
        System.out.println("V52_PRE_SUPER_RETHROW:" + instantiate("InitV52PreSuperRethrow", b4.build()));

        // 5. v52: pre-super try { nop; } catch (Throwable) { super(); return; } with locals=[UninitializedThis] -> OK
        ClassBuilder b5 = ClassBuilder.of("InitV52PreSuperCallSuper").version(52, 0);
        int throwableCp5 = b5.cp().classInfo("java/lang/Throwable");
        b5.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).nop().label(e);
            c.aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
            c.label(h).pop().aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(6, new byte[] { 6 }, 1, objectVar(throwableCp5), 1));
        });
        System.out.println("V52_PRE_SUPER_CALL_SUPER:" + instantiate("InitV52PreSuperCallSuper", b5.build()));

        // 6. v52: pre-super try { nop; } catch (Throwable) { return; } with locals=[UninitializedThis] -> VerifyError
        ClassBuilder b6 = ClassBuilder.of("InitV52PreSuperReturn").version(52, 0);
        int throwableCp6 = b6.cp().classInfo("java/lang/Throwable");
        b6.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).nop().label(e);
            c.aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
            c.label(h).pop().returnVoid();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(6, new byte[] { 6 }, 1, objectVar(throwableCp6), 1));
        });
        System.out.println("V52_PRE_SUPER_RETURN:" + instantiate("InitV52PreSuperReturn", b6.build()));

        // 7. v52: try { super(); } catch (Throwable) { throw t; } with locals=[UninitializedThis] -> VerifyError
        ClassBuilder b7 = ClassBuilder.of("InitV52SuperCatchUninit").version(52, 0);
        int throwableCp7 = b7.cp().classInfo("java/lang/Throwable");
        b7.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
            c.label(h).athrow();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(5, new byte[] { 6 }, 1, objectVar(throwableCp7), 1));
        });
        System.out.println("V52_SUPER_CATCH_UNINIT:" + instantiate("InitV52SuperCatchUninit", b7.build()));

        // 8. v52: try { super(); } catch (Throwable) { throw t; } with locals=[Top] -> VerifyError
        ClassBuilder b8 = ClassBuilder.of("InitV52SuperCatchTop").version(52, 0);
        int throwableCp8 = b8.cp().classInfo("java/lang/Throwable");
        b8.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
            c.label(h).athrow();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(5, new byte[] { 0 }, 1, objectVar(throwableCp8), 1));
        });
        System.out.println("V52_SUPER_CATCH_TOP:" + instantiate("InitV52SuperCatchTop", b8.build()));

        // 9. v52: try { super(); } catch (Throwable) { super(); return; } with locals=[UninitializedThis] -> VerifyError
        ClassBuilder b9 = ClassBuilder.of("InitV52DoubleSuper").version(52, 0);
        int throwableCp9 = b9.cp().classInfo("java/lang/Throwable");
        b9.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.label(s).aload(0).invokespecial("java/lang/Object", "<init>", "()V").label(e).returnVoid();
            c.label(h).pop().aload(0).invokespecial("java/lang/Object", "<init>", "()V").returnVoid();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(5, new byte[] { 6 }, 1, objectVar(throwableCp9), 1));
        });
        System.out.println("V52_DOUBLE_SUPER:" + instantiate("InitV52DoubleSuper", b9.build()));

        // 10. v52: post-super try { nop; } catch (Throwable) { return; } with locals=[ThisClass] -> OK
        ClassBuilder b10 = ClassBuilder.of("InitV52PostSuperReturn").version(52, 0);
        int thisCp10 = b10.cp().classInfo("InitV52PostSuperReturn");
        int throwableCp10 = b10.cp().classInfo("java/lang/Throwable");
        b10.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label s = c.newLabel();
            CodeBuilder.Label e = c.newLabel();
            CodeBuilder.Label h = c.newLabel();
            c.aload(0).invokespecial("java/lang/Object", "<init>", "()V");
            c.label(s).nop().label(e).returnVoid();
            c.label(h).pop().returnVoid();
            c.tryCatch(s, e, h, "java/lang/Throwable");
            c.withCodeAttribute("StackMapTable",
                    fullFrame(6, objectVar(thisCp10), 1, objectVar(throwableCp10), 1));
        });
        System.out.println("V52_POST_SUPER_RETURN:" + instantiate("InitV52PostSuperReturn", b10.build()));

        // 11. v52: StackMapTable with UninitializedThis ONLY on stack (locals=[Top]) -> VerifyError
        // JVMS 4.10.1.6 derives flagThisUninit strictly from locals, never from operand stack.
        ClassBuilder b11 = ClassBuilder.of("InitV52UninitOnStackOnly").version(52, 0);
        b11.withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 2, 1, c -> {
            CodeBuilder.Label target = c.newLabel();
            c.aload(0);
            c.gotoLabel(target);
            c.label(target);
            c.invokespecial("java/lang/Object", "<init>", "()V");
            c.returnVoid();
            c.withCodeAttribute("StackMapTable",
                    fullFrame(4, new byte[] { 0 }, 1, new byte[] { 6 }, 1));
        });
        System.out.println("V52_UNINIT_ON_STACK_ONLY:" + instantiate("InitV52UninitOnStackOnly", b11.build()));
    }
}
