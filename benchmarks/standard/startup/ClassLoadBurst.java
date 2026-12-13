import java.io.*;
import java.math.*;
import java.net.*;
import java.nio.*;
import java.nio.charset.*;
import java.text.*;
import java.time.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import java.util.function.*;
import java.util.regex.*;
import java.util.stream.*;

/**
 * Cold class-loading stress test: touches a broad slice of java.base classes while invoking only
 * a tiny fraction of their methods, matching real-world CLI/microservice startup behavior.
 */
public final class ClassLoadBurst {
    public static void main(String[] args) throws Exception {
        int acc = 0;

        List<String> list = new ArrayList<>();
        list.add("alpha");
        list.add("beta");
        acc += list.size();

        LinkedList<Integer> linked = new LinkedList<>();
        linked.add(1);
        acc += linked.getFirst();

        ArrayDeque<String> deque = new ArrayDeque<>();
        deque.push("x");
        acc += deque.pop().length();

        Map<String, Integer> map = new HashMap<>();
        map.put("k", 7);
        acc += map.get("k");

        Map<String, Integer> lmap = new LinkedHashMap<>();
        lmap.put("a", 2);
        acc += lmap.size();

        NavigableMap<String, Integer> tmap = new TreeMap<>();
        tmap.put("b", 3);
        acc += tmap.firstEntry().getValue();

        Set<String> hset = new HashSet<>();
        hset.add("z");
        acc += hset.size();

        Set<String> tset = new TreeSet<>();
        tset.add("y");
        acc += tset.size();

        ConcurrentHashMap<String, Integer> cmap = new ConcurrentHashMap<>();
        cmap.put("c", 5);
        acc += cmap.get("c");

        ConcurrentLinkedQueue<String> cqueue = new ConcurrentLinkedQueue<>();
        cqueue.offer("q");
        acc += cqueue.poll().length();

        PriorityQueue<Integer> pq = new PriorityQueue<>();
        pq.add(9);
        acc += pq.peek();

        BitSet bs = new BitSet(64);
        bs.set(3);
        acc += bs.cardinality();

        Properties props = new Properties();
        props.setProperty("p", "1");
        acc += props.size();

        UUID uuid = new UUID(1L, 2L);
        acc += uuid.toString().length();

        Optional<String> opt = Optional.of("ok");
        acc += opt.map(String::length).orElse(0);

        StringJoiner joiner = new StringJoiner(",");
        joiner.add("a").add("b");
        acc += joiner.toString().length();

        StringTokenizer tok = new StringTokenizer("one two three");
        acc += tok.countTokens();

        Formatter fmt = new Formatter();
        fmt.format("%s=%d", "n", 42);
        acc += fmt.toString().length();
        fmt.close();

        AtomicInteger ai = new AtomicInteger(10);
        AtomicLong al = new AtomicLong(20);
        AtomicReference<String> ar = new AtomicReference<>("ref");
        acc += ai.incrementAndGet() + (int) al.get() + ar.get().length();

        BigInteger bi = BigInteger.valueOf(123456789L).multiply(BigInteger.valueOf(97L));
        BigDecimal bd = new BigDecimal("3.14159").add(BigDecimal.ONE);
        acc += bi.bitLength() + bd.scale();

        ByteBuffer bb = ByteBuffer.allocate(32);
        bb.putInt(0x12345678);
        bb.flip();
        acc += bb.getInt() & 0xFF;

        CharBuffer cb = StandardCharsets.UTF_8.decode(ByteBuffer.wrap("hello".getBytes(StandardCharsets.UTF_8)));
        acc += cb.length();

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        DataOutputStream dos = new DataOutputStream(baos);
        dos.writeInt(99);
        dos.flush();
        acc += baos.size();

        BufferedReader br = new BufferedReader(new StringReader("line1\nline2"));
        acc += br.readLine().length();

        Pattern pat = Pattern.compile("[a-z]+([0-9]+)");
        Matcher m = pat.matcher("item42");
        if (m.matches()) {
            acc += Integer.parseInt(m.group(1));
        }

        LocalDate date = LocalDate.of(2026, 12, 11);
        LocalTime time = LocalTime.of(12, 30, 0);
        LocalDateTime ldt = LocalDateTime.of(date, time);
        Instant inst = ldt.toInstant(ZoneOffset.UTC);
        Duration dur = Duration.ofSeconds(60);
        acc += (int) (inst.getEpochSecond() & 0xFF) + (int) dur.getSeconds();

        URI uri = new URI("https://example.com/path?q=1");
        acc += uri.getHost().length();

        DecimalFormat df = new DecimalFormat("0.00");
        acc += df.format(12.5).length();

        Predicate<Integer> pred = x -> (x & 1) == 0;
        long evens = IntStream.range(0, 16).boxed().filter(pred).count();
        acc += (int) evens;

        if (acc == 0) {
            throw new AssertionError("unreachable");
        }
        System.out.println("ClassLoadBurst=" + acc);
    }
}
