import java.awt.Color;
import java.awt.EventQueue;
import java.awt.Frame;
import java.awt.KeyboardFocusManager;
import java.awt.Rectangle;
import java.awt.Robot;
import java.awt.image.BufferedImage;

public class Test {
    public static void main(String[] args) throws Exception {
        final Frame[] holder = new Frame[1];
        EventQueue.invokeAndWait(new Runnable() {
            @Override
            public void run() {
                Frame f = new Frame("robot-test");
                f.setBackground(Color.BLUE);
                f.setSize(160, 120);
                f.setLocation(40, 40);
                f.setVisible(true);
                holder[0] = f;
            }
        });
        try {
            Robot robot = new Robot();
            robot.waitForIdle();
            BufferedImage shot = robot.createScreenCapture(new Rectangle(40, 40, 32, 32));
            KeyboardFocusManager kfm = KeyboardFocusManager.getCurrentKeyboardFocusManager();
            System.out.println("CAPTURE:" + shot.getWidth() + "x" + shot.getHeight() + "|KFM:" + (kfm != null));
        } finally {
            EventQueue.invokeAndWait(new Runnable() {
                @Override
                public void run() {
                    if (holder[0] != null) {
                        holder[0].dispose();
                    }
                }
            });
        }
    }
}
