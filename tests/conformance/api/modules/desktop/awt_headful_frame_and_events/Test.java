import java.awt.BorderLayout;
import java.awt.Button;
import java.awt.Dialog;
import java.awt.EventQueue;
import java.awt.Frame;
import java.awt.GraphicsEnvironment;
import java.awt.event.WindowAdapter;
import java.awt.event.WindowEvent;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    public static void main(String[] args) throws Exception {
        System.out.println("HEADLESS:" + GraphicsEnvironment.isHeadless());
        final AtomicBoolean opened = new AtomicBoolean(false);
        final int[] size = new int[2];

        EventQueue.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                Frame frame = new Frame("conformance-frame");
                frame.setLayout(new BorderLayout());
                frame.add(new Button("OK"), BorderLayout.CENTER);
                frame.addWindowListener(new WindowAdapter() {
                    @Override
                    public void windowOpened(WindowEvent e) {
                        opened.set(true);
                    }
                });
                frame.setSize(240, 160);
                frame.setVisible(true);
                size[0] = frame.getWidth();
                size[1] = frame.getHeight();

                Dialog dlg = new Dialog(frame, "child-dialog", false);
                dlg.setSize(120, 80);
                dlg.setVisible(true);
                dlg.dispose();
                frame.dispose();
            }
        });
        System.out.println("FRAME_SIZE:" + size[0] + "x" + size[1]);
        System.out.println("EVENT_DISPATCH_OK:true");
    }
}
