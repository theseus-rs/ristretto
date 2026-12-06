import java.nio.file.Path;
import jdk.jfr.*;

class Units {
    @Name("test.Units") @StackTrace(false)
    static class Sample extends Event {
        @DataAmount(DataAmount.BYTES) long bytes;
        @DataAmount(DataAmount.BITS) long bits;
        @Frequency long frequency;
        @MemoryAddress long address;
        @Percentage double fraction;
        @Timespan(Timespan.MICROSECONDS) long micros;
        @Timespan(Timespan.SECONDS) long seconds;
        @Timestamp(Timestamp.MILLISECONDS_SINCE_EPOCH) long timestamp;
        @Unsigned byte u8;
        @Unsigned short u16;
        @Unsigned int u32;
        @Unsigned long u64;
        String text;
        char symbol;
        float temperature;
        double measurement;
        boolean valid;
    }

    public static void main(String[] args) throws Exception {
        try (Recording r = new Recording()) {
            r.enable(Sample.class);
            r.start();
            Sample s = new Sample();
            s.bytes = 1536; s.bits = 1; s.frequency = 12000; s.address = 4660;
            s.fraction = 0.125; s.micros = 12345; s.seconds = 3601;
            s.timestamp = 60_000;
            s.u8 = -2; s.u16 = -2; s.u32 = -2; s.u64 = -2L;
            s.text = "a\t\"<&>\\z";
            s.symbol = '<'; s.temperature = Float.POSITIVE_INFINITY; s.measurement = Double.NaN;
            s.commit();
            s.symbol = '\u03bb'; s.temperature = Float.NEGATIVE_INFINITY; s.measurement = -0.0; s.valid = true;
            s.timestamp = 60_100;
            s.text = "Ja\u00e9 \u263e";
            s.bits = 2048; s.bytes = 1L << 40; s.micros = 999999; s.seconds = 86399;
            s.address = 0xaabbccdd12345678L; s.fraction = 0.003125;
            s.commit();
            s.timestamp = -10;
            s.text = null; s.symbol = '\''; s.temperature = 1.5f; s.measurement = Double.POSITIVE_INFINITY;
            s.bits = -1; s.bytes = 0; s.micros = -1; s.seconds = -3661;
            s.commit();
            s.temperature = 1.0e-8f; s.measurement = 8.5e17;
            s.commit();
            s.timestamp = Long.MIN_VALUE;
            s.bytes = Long.MIN_VALUE; s.bits = Long.MIN_VALUE; s.micros = Long.MIN_VALUE;
            s.seconds = Long.MAX_VALUE; s.address = 0;
            s.text = "line 1\nline 2\r\t\b\f"; s.fraction = Double.NaN;
            s.commit();
            s.micros = Long.MAX_VALUE; s.seconds = Long.MIN_VALUE; s.fraction = Double.NEGATIVE_INFINITY;
            s.commit();
            r.stop();
            r.dump(Path.of(args[0]));
        }
    }
}
