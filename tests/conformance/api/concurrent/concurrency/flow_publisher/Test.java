import java.util.*;
import java.util.concurrent.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        final List<Integer> received = Collections.synchronizedList(new ArrayList<Integer>());
        final CountDownLatch completed = new CountDownLatch(1);
        final Throwable[] errorHolder = new Throwable[1];

        try (SubmissionPublisher<Integer> pub = new SubmissionPublisher<Integer>()) {
            pub.subscribe(new Flow.Subscriber<Integer>() {
                private Flow.Subscription sub;

                @Override public void onSubscribe(Flow.Subscription subscription) {
                    this.sub = subscription;
                    subscription.request(1); // demand-driven backpressure 1 at a time
                }
                @Override public void onNext(Integer item) {
                    received.add(item);
                    sub.request(1);
                }
                @Override public void onError(Throwable t) {
                    errorHolder[0] = t;
                    completed.countDown();
                }
                @Override public void onComplete() {
                    completed.countDown();
                }
            });

            for (int i = 1; i <= 10; i++) {
                pub.submit(i);
            }
        } // close() signals onComplete()

        Checks.assertTrue(completed.await(5, TimeUnit.SECONDS), "Flow subscriber completed");
        Checks.assertTrue(errorHolder[0] == null, "no Flow error");
        Checks.assertEquals(received.toString(), "[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]", "in-order delivery");

        System.out.println("API.CONCURRENT.FLOW_PUBLISHER passed");
    }
}
