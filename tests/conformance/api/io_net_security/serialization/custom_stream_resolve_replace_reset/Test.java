import java.io.*;
import java.util.ArrayList;
import java.util.List;

public class Test {
    static final List<String> VALIDATION_LOG = new ArrayList<String>();

    static class Token implements Serializable {
        private static final long serialVersionUID = 1L;
        final String value;
        Token(String value) { this.value = value; }
    }

    static class Validated implements Serializable {
        private static final long serialVersionUID = 1L;
        final int tag;
        final boolean shouldFail;

        Validated(int tag, boolean shouldFail) {
            this.tag = tag;
            this.shouldFail = shouldFail;
        }

        private void readObject(ObjectInputStream in) throws IOException, ClassNotFoundException {
            in.defaultReadObject();
            in.registerValidation(new ObjectInputValidation() {
                @Override
                public void validateObject() throws InvalidObjectException {
                    VALIDATION_LOG.add("P10:" + tag);
                    if (shouldFail) {
                        throw new InvalidObjectException("rejected:" + tag);
                    }
                }
            }, 10);
            in.registerValidation(new ObjectInputValidation() {
                @Override
                public void validateObject() {
                    VALIDATION_LOG.add("P20:" + tag);
                }
            }, 20);
        }
    }

    static class CustomOOS extends ObjectOutputStream {
        CustomOOS(OutputStream out) throws IOException {
            super(out);
            enableReplaceObject(true);
        }

        @Override
        protected Object replaceObject(Object obj) {
            if (obj instanceof Token) {
                Token t = (Token) obj;
                if (!t.value.startsWith("REPL:")) {
                    return new Token("REPL:" + t.value);
                }
            }
            return obj;
        }

        @Override
        protected void annotateClass(Class<?> cl) throws IOException {
            writeUTF("ANN:" + cl.getSimpleName());
        }
    }

    static class CustomOIS extends ObjectInputStream {
        final List<String> annotations = new ArrayList<String>();

        CustomOIS(InputStream in) throws IOException {
            super(in);
            enableResolveObject(true);
        }

        @Override
        protected Object resolveObject(Object obj) {
            if (obj instanceof Token) {
                return new Token(((Token) obj).value + ":RESOLVED");
            }
            return obj;
        }

        @Override
        protected Class<?> resolveClass(ObjectStreamClass desc) throws IOException, ClassNotFoundException {
            annotations.add(readUTF());
            return super.resolveClass(desc);
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. Custom replaceObject / resolveObject / annotateClass / reset() breaking handle sharing
        Token shared = new Token("orig");
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (CustomOOS oos = new CustomOOS(baos)) {
            oos.writeObject(shared);
            oos.writeObject(shared);
            oos.reset();
            oos.writeObject(shared);
        }
        try (CustomOIS ois = new CustomOIS(new ByteArrayInputStream(baos.toByteArray()))) {
            Token t1 = (Token) ois.readObject();
            Token t2 = (Token) ois.readObject();
            Token t3 = (Token) ois.readObject();
            System.out.println("TOKENS:" + t1.value + "|SAME_12=" + (t1 == t2) + "|SAME_13=" + (t1 == t3));
            System.out.println("ANNS:" + ois.annotations);
        }

        // 2. ObjectInputValidation priority ordering (higher priority runs first)
        VALIDATION_LOG.clear();
        ByteArrayOutputStream vOut = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(vOut)) {
            oos.writeObject(new Validated(1, false));
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(vOut.toByteArray()))) {
            Validated v = (Validated) ois.readObject();
            System.out.println("VAL_OK:" + v.tag + ":" + VALIDATION_LOG);
        }

        // 3. ObjectInputValidation throwing InvalidObjectException
        VALIDATION_LOG.clear();
        ByteArrayOutputStream fOut = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(fOut)) {
            oos.writeObject(new Validated(2, true));
        }
        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(fOut.toByteArray()))) {
            ois.readObject();
            System.out.println("VAL_FAIL:UNEXPECTED_OK");
        } catch (InvalidObjectException e) {
            System.out.println("VAL_FAIL:IOE:" + e.getMessage() + ":" + VALIDATION_LOG);
        }
    }
}
