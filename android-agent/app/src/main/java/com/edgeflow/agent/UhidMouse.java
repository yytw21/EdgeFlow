package com.edgeflow.agent;

import android.system.Os;
import android.system.OsConstants;

import java.io.FileDescriptor;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;

/**
 * Pure-Java Linux /dev/uhid virtual HID Mouse driver (runs under adb shell uid=2000, group uhid).
 * Registers a real kernel InputDevice with SOURCE_MOUSE so Android / ColorOS / HyperOS renders
 * the native OS hardware mouse arrow automatically.
 */
public final class UhidMouse {
    private static final int UHID_DESTROY = 1;
    private static final int UHID_CREATE2 = 11;
    private static final int UHID_INPUT2 = 12;

    // Standard 52-byte USB HID Boot Mouse Report Descriptor (3 buttons + X/Y relative + Wheel)
    private static final byte[] MOUSE_REPORT_DESC = new byte[]{
            0x05, 0x01,       // Usage Page (Generic Desktop)
            0x09, 0x02,       // Usage (Mouse)
            (byte) 0xA1, 0x01,// Collection (Application)
            0x09, 0x01,       //   Usage (Pointer)
            (byte) 0xA1, 0x00,//   Collection (Physical)
            0x05, 0x09,       //     Usage Page (Buttons)
            0x19, 0x01,       //     Usage Minimum (1)
            0x29, 0x05,       //     Usage Maximum (5)
            0x15, 0x00,       //     Logical Minimum (0)
            0x25, 0x01,       //     Logical Maximum (1)
            (byte) 0x95, 0x05,//     Report Count (5)
            0x75, 0x01,       //     Report Size (1)
            (byte) 0x81, 0x02,//     Input (Data, Variable, Absolute)
            (byte) 0x95, 0x01,//     Report Count (1)
            0x75, 0x03,       //     Report Size (3)
            (byte) 0x81, 0x01,//     Input (Constant) - 3-bit padding
            0x05, 0x01,       //     Usage Page (Generic Desktop)
            0x09, 0x30,       //     Usage (X)
            0x09, 0x31,       //     Usage (Y)
            0x09, 0x38,       //     Usage (Wheel)
            0x15, (byte) 0x81,//     Logical Minimum (-127)
            0x25, 0x7F,       //     Logical Maximum (127)
            0x75, 0x08,       //     Report Size (8)
            (byte) 0x95, 0x03,//     Report Count (3)
            (byte) 0x81, 0x06,//     Input (Data, Variable, Relative)
            (byte) 0xC0,      //   End Collection
            (byte) 0xC0       // End Collection
    };

    private FileDescriptor fd;
    private int lastX = -1;
    private int lastY = -1;

    public boolean open() {
        try {
            fd = Os.open("/dev/uhid", OsConstants.O_RDWR | OsConstants.O_NONBLOCK, 0);
            ByteBuffer ev = ByteBuffer.allocate(4380).order(ByteOrder.LITTLE_ENDIAN);
            ev.putInt(0, UHID_CREATE2);
            putCString(ev, 4, "EdgeFlow Virtual Mouse");
            putCString(ev, 196, "edgeflow-uhid-mouse-1");
            ev.putShort(260, (short) MOUSE_REPORT_DESC.length);
            ev.putShort(262, (short) 0x06); // BUS_VIRTUAL
            ev.putInt(264, 0x18D1);
            ev.putInt(268, 0xEF20);
            ev.putInt(272, 1);
            ev.putInt(276, 0);
            ev.position(280);
            ev.put(MOUSE_REPORT_DESC);
            Os.write(fd, ev.array(), 0, 4380);
            System.out.println("[UhidMouse] Registered /dev/uhid hardware mouse OK!");
            return true;
        } catch (Throwable t) {
            System.err.println("[UhidMouse] Failed to open /dev/uhid: " + t.getMessage());
            fd = null;
            return false;
        }
    }

    public boolean isReady() {
        return fd != null;
    }

    public void resetPosition() {
        lastX = -1;
        lastY = -1;
    }

    public void sendState(int x, int y, int buttons, int wheelDelta) {
        if (fd == null) return;
        int dx = 0;
        int dy = 0;
        if (lastX >= 0 && lastY >= 0) {
            dx = x - lastX;
            dy = y - lastY;
        }
        lastX = x;
        lastY = y;

        int wheel = 0;
        if (wheelDelta != 0) {
            wheel = (wheelDelta > 0) ? 1 : -1;
        }

        // Send in steps if delta exceeds signed byte range [-127, 127]
        do {
            int stepX = Math.max(-127, Math.min(127, dx));
            int stepY = Math.max(-127, Math.min(127, dy));
            dx -= stepX;
            dy -= stepY;
            writeInput(buttons & 0x1F, stepX, stepY, wheel);
            wheel = 0;
        } while (dx != 0 || dy != 0);
    }

    private void writeInput(int buttons, int dx, int dy, int wheel) {
        if (fd == null) return;
        try {
            ByteBuffer ev = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN);
            ev.putInt(0, UHID_INPUT2);
            ev.putShort(4, (short) 4);
            ev.put(6, (byte) buttons);
            ev.put(7, (byte) dx);
            ev.put(8, (byte) dy);
            ev.put(9, (byte) wheel);
            Os.write(fd, ev.array(), 0, 10);
        } catch (Throwable ignored) {
        }
    }

    public void close() {
        if (fd != null) {
            try {
                ByteBuffer ev = ByteBuffer.allocate(4).order(ByteOrder.LITTLE_ENDIAN);
                ev.putInt(0, UHID_DESTROY);
                Os.write(fd, ev.array(), 0, 4);
                Os.close(fd);
            } catch (Throwable ignored) {
            }
            fd = null;
        }
    }

    private static void putCString(ByteBuffer bb, int offset, String s) {
        byte[] b = s.getBytes();
        for (int i = 0; i < b.length; i++) {
            bb.put(offset + i, b[i]);
        }
    }
}
