import java.io.*;

public class Test {
    static class FailingRes implements AutoCloseable {
        @Override
        public void close() throws IOException {
            throw new IOException("close-err");
        }
    }

    static void preciseRethrow(boolean eof) throws EOFException, FileNotFoundException {
        try {
            if (eof) {
                throw new EOFException("eof");
            }
            throw new FileNotFoundException("fnf");
        } catch (Exception e) {
            // JLS §11.2.2: effectively-final catch parameter rethrows only the checked types thrown in try
            throw e;
        }
    }

    static String multiCatch(int mode) {
        try {
            if (mode == 0) {
                throw new IllegalArgumentException("arg");
            }
            throw new IllegalStateException("state");
        } catch (IllegalArgumentException | IllegalStateException e) {
            return e.getClass().getSimpleName() + ":" + e.getMessage();
        }
    }

    public static void main(String[] args) {
        try {
            preciseRethrow(true);
        } catch (IOException e) {
            System.out.println("rethrow1=" + e.getClass().getSimpleName());
        }
        try {
            preciseRethrow(false);
        } catch (IOException e) {
            System.out.println("rethrow2=" + e.getClass().getSimpleName());
        }
        System.out.println("mc0=" + multiCatch(0) + " mc1=" + multiCatch(1));
        try (FailingRes r = new FailingRes()) {
            throw new IOException("body-err");
        } catch (IOException e) {
            System.out.println("twr=" + e.getMessage() + " suppressed=" + e.getSuppressed().length
                + ":" + e.getSuppressed()[0].getMessage());
        }
    }
}
