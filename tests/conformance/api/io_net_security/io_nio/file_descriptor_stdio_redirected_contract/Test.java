import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.SyncFailedException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import support.Checks;

public class Test {
    interface IoAction {
        void run() throws IOException;
    }

    private static int javaMajorVersion() {
        String spec = System.getProperty("java.specification.version");
        if (spec.startsWith("1.")) {
            return Integer.parseInt(spec.substring(2));
        }
        return Integer.parseInt(spec);
    }

    private static void assertIoErrorNotMissingFd(String label, IoAction action) {
        try {
            action.run();
            throw new AssertionError(label + " unexpectedly succeeded");
        } catch (IOException expected) {
            String msg = expected.getMessage();
            if (msg != null) {
                Checks.assertTrue(
                        !msg.contains("bad fd") && !msg.contains("File handle not found"),
                        label + " reported missing fd error: " + msg);
            }
        }
    }

    private static String readRemaining(FileInputStream in) throws IOException {
        byte[] buf = new byte[32];
        int total = 0;
        int n;
        while ((n = in.read(buf, total, buf.length - total)) != -1) {
            total += n;
        }
        return new String(buf, 0, total, StandardCharsets.UTF_8);
    }

    public static void main(String[] args) throws Exception {
        FileDescriptor.in.sync();
        FileDescriptor.out.sync();
        FileDescriptor.err.sync();

        boolean invalidSyncFailed = false;
        try {
            new FileDescriptor().sync();
        } catch (SyncFailedException expected) {
            invalidSyncFailed = true;
        }
        Checks.assertTrue(invalidSyncFailed, "new FileDescriptor().sync() must throw SyncFailedException");

        final FileInputStream in = new FileInputStream(FileDescriptor.in);
        final FileChannel inChannel = in.getChannel();
        Checks.assertEquals(0, in.available(), "redirected stdin available() must be 0");

        boolean isWindows = System.getProperty("os.name").toLowerCase().contains("win");
        if (isWindows) {
            assertIoErrorNotMissingFd("inChannel.size() on Windows", new IoAction() {
                @Override
                public void run() throws IOException {
                    inChannel.size();
                }
            });
        } else {
            Checks.assertEquals(0L, inChannel.size(), "redirected stdin size() on Unix must be 0");
        }

        assertIoErrorNotMissingFd("inChannel.read(buf, 0)", new IoAction() {
            @Override
            public void run() throws IOException {
                inChannel.read(ByteBuffer.allocate(4), 0);
            }
        });
        assertIoErrorNotMissingFd("inChannel.position()", new IoAction() {
            @Override
            public void run() throws IOException {
                inChannel.position();
            }
        });
        assertIoErrorNotMissingFd("inChannel.position(0)", new IoAction() {
            @Override
            public void run() throws IOException {
                inChannel.position(0);
            }
        });
        assertIoErrorNotMissingFd("inChannel.tryLock(0, 4, true)", new IoAction() {
            @Override
            public void run() throws IOException {
                inChannel.tryLock(0, 4, true);
            }
        });
        assertIoErrorNotMissingFd("FileOutputStream(FileDescriptor.in).write", new IoAction() {
            @Override
            public void run() throws IOException {
                new FileOutputStream(FileDescriptor.in).write(new byte[] {'x'});
            }
        });

        int major = javaMajorVersion();
        if (major >= 25) {
            long skipped = in.skip(4);
            Checks.assertEquals(4L, skipped, "JDK 25+ skip(4) on non-regular stdin");
            Checks.assertEquals((int) '4', in.read(), "byte after skip(4)");
            try {
                Method readN = FileInputStream.class.getMethod("readNBytes", int.class);
                Method readAll = FileInputStream.class.getMethod("readAllBytes");
                String s1 = new String((byte[]) readN.invoke(in, 2), StandardCharsets.UTF_8);
                String s2 = new String((byte[]) readAll.invoke(in), StandardCharsets.UTF_8);
                Checks.assertEquals("56", s1, "readNBytes(2)");
                Checks.assertEquals("789", s2, "readAllBytes()");
            } catch (InvocationTargetException wrapped) {
                Throwable cause = wrapped.getCause();
                if (cause instanceof Exception) {
                    throw (Exception) cause;
                }
                throw wrapped;
            }
        } else {
            assertIoErrorNotMissingFd("JDK 8-21 skip(4) on non-seekable stdin", new IoAction() {
                @Override
                public void run() throws IOException {
                    in.skip(4);
                }
            });
            if (major == 17 || major == 21) {
                // OpenJDK 17 & 21 FileInputStream.readNBytes/readAllBytes call position0() without
                // checking isRegularFile0() (JDK-8341666), so non-seekable streams fail with ESPIPE.
                assertIoErrorNotMissingFd("JDK 17/21 readNBytes(2) on non-seekable stdin", new IoAction() {
                    @Override
                    public void run() throws IOException {
                        try {
                            Method readN = FileInputStream.class.getMethod("readNBytes", int.class);
                            readN.invoke(in, 2);
                        } catch (InvocationTargetException wrapped) {
                            if (wrapped.getCause() instanceof IOException) {
                                throw (IOException) wrapped.getCause();
                            }
                            throw new RuntimeException(wrapped.getCause());
                        } catch (ReflectiveOperationException e) {
                            throw new RuntimeException(e);
                        }
                    }
                });
            }
            Checks.assertEquals("0123456789", readRemaining(in), "stdin remains readable after failed skip");
        }

        final FileChannel outChannel = new FileOutputStream(FileDescriptor.out).getChannel();
        final FileChannel errChannel = new FileOutputStream(FileDescriptor.err).getChannel();
        outChannel.force(true);
        outChannel.force(false);
        errChannel.force(true);
        errChannel.force(false);

        Checks.assertEquals(
                3,
                errChannel.write(ByteBuffer.wrap("err".getBytes(StandardCharsets.UTF_8))),
                "errChannel.write");
        Checks.assertEquals(
                4L,
                errChannel.write(new ByteBuffer[] {
                        ByteBuffer.wrap("v1".getBytes(StandardCharsets.UTF_8)),
                        ByteBuffer.wrap("v2".getBytes(StandardCharsets.UTF_8))
                }),
                "errChannel.writev");

        for (final FileChannel ch : new FileChannel[] {outChannel, errChannel}) {
            assertIoErrorNotMissingFd("output channel pwrite", new IoAction() {
                @Override
                public void run() throws IOException {
                    ch.write(ByteBuffer.wrap(new byte[] {'x'}), 0);
                }
            });
            assertIoErrorNotMissingFd("output channel truncate", new IoAction() {
                @Override
                public void run() throws IOException {
                    ch.truncate(0);
                }
            });
            assertIoErrorNotMissingFd("output channel tryLock", new IoAction() {
                @Override
                public void run() throws IOException {
                    ch.tryLock();
                }
            });
            assertIoErrorNotMissingFd("output channel position", new IoAction() {
                @Override
                public void run() throws IOException {
                    ch.position();
                }
            });
        }

        System.out.println("API.IONIO.FILE_DESCRIPTOR_STDIO_REDIRECTED_CONTRACT passed");
    }
}
