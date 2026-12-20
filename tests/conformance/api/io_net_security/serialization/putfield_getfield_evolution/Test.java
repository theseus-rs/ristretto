import java.io.*;

public class Test {
    static class EvolvedV1 implements Serializable {
        private static final long serialVersionUID = 101L;
        private static final ObjectStreamField[] serialPersistentFields = {
            new ObjectStreamField("id", int.class),
            new ObjectStreamField("name", String.class),
            new ObjectStreamField("legacy", double.class)
        };
        int id;
        String name;
        double legacy;
        boolean nameWasDefaulted;
        boolean missingWasDefaulted;
        int missingVal;

        EvolvedV1(int id, String name, double legacy) {
            this.id = id;
            this.name = name;
            this.legacy = legacy;
        }

        private void writeObject(ObjectOutputStream out) throws IOException {
            ObjectOutputStream.PutField fields = out.putFields();
            fields.put("id", id);
            fields.put("name", name);
            fields.put("legacy", legacy);
            out.writeFields();
        }

        private void readObject(ObjectInputStream in) throws IOException, ClassNotFoundException {
            ObjectInputStream.GetField fields = in.readFields();
            this.id = fields.get("id", -1);
            this.nameWasDefaulted = fields.defaulted("name");
            this.name = (String) fields.get("name", "fallback");
            this.legacy = fields.get("legacy", -9.5);
            try {
                fields.defaulted("nonexistent");
                this.missingWasDefaulted = false;
            } catch (IllegalArgumentException e) {
                this.missingWasDefaulted = true;
            }
            try {
                fields.get("nonexistent", 777);
                this.missingVal = 777;
            } catch (IllegalArgumentException e) {
                this.missingVal = -777;
            }
        }
    }

    static class PartialFields implements Serializable {
        private static final long serialVersionUID = 202L;
        private static final ObjectStreamField[] serialPersistentFields = {
            new ObjectStreamField("present", int.class),
            new ObjectStreamField("omitted", String.class)
        };
        int present;
        String omitted;
        boolean presentDefaulted;
        boolean omittedDefaulted;

        PartialFields(int present, String omitted) {
            this.present = present;
            this.omitted = omitted;
        }

        private void writeObject(ObjectOutputStream out) throws IOException {
            ObjectOutputStream.PutField pf = out.putFields();
            pf.put("present", present);
            // intentionally omit "omitted" so it stays null in stream
            out.writeFields();
        }

        private void readObject(ObjectInputStream in) throws IOException, ClassNotFoundException {
            ObjectInputStream.GetField gf = in.readFields();
            this.presentDefaulted = gf.defaulted("present");
            this.omittedDefaulted = gf.defaulted("omitted");
            this.present = gf.get("present", -1);
            this.omitted = (String) gf.get("omitted", "default-val");
        }
    }

    public static void main(String[] args) throws Exception {
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ObjectOutputStream oos = new ObjectOutputStream(baos)) {
            oos.writeObject(new EvolvedV1(99, "widget", 3.25));
            oos.writeObject(new PartialFields(55, "ignored"));
        }

        try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            EvolvedV1 e = (EvolvedV1) ois.readObject();
            System.out.println("EVOLVED:" + e.id + "|" + e.name + "|" + e.legacy
                    + "|nameDef=" + e.nameWasDefaulted
                    + "|missingDef=" + e.missingWasDefaulted
                    + "|missingVal=" + e.missingVal);
            PartialFields p = (PartialFields) ois.readObject();
            System.out.println("PARTIAL:" + p.present + "|" + p.omitted
                    + "|pDef=" + p.presentDefaulted + "|oDef=" + p.omittedDefaulted);
        }
    }
}
