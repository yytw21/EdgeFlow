package com.edgeflow.agent;

import android.os.Build;
import android.os.Looper;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;

public final class EdgeFlowAgent {
    private static final int PROTOCOL_VERSION = 1;

    private static final int MSG_HELLO_REQ = 0x01;
    private static final int MSG_PING = 0x02;
    private static final int MSG_MOUSE_EVENT = 0x03;
    private static final int MSG_KEY_EVENT = 0x04;
    private static final int MSG_CLIPBOARD_SYNC = 0x05;
    private static final int MSG_AUDIO_CTRL = 0x06;

    private static final int MSG_HELLO_ACK = 0x81;
    private static final int MSG_PONG = 0x82;

    public static void main(String[] args) {
        int controlPort = 27183;
        int audioPort = 27184;
        for (int i = 0; i < args.length - 1; i++) {
            if ("--port".equals(args[i])) {
                controlPort = Integer.parseInt(args[++i]);
            } else if ("--audio-port".equals(args[i])) {
                audioPort = Integer.parseInt(args[++i]);
            }
        }

        if (Looper.getMainLooper() == null) {
            Looper.prepareMainLooper();
        }

        System.out.println("[EdgeFlowAgent] Starting on Android " + Build.VERSION.RELEASE
                + " (API " + Build.VERSION.SDK_INT + ")");

        final InputInjector injector;
        try {
            injector = new InputInjector();
        } catch (Throwable t) {
            System.err.println("[EdgeFlowAgent] Failed to initialize InputInjector: " + t);
            t.printStackTrace();
            System.exit(1);
            return;
        }

        System.out.println("[EdgeFlowAgent] Display: " + injector.getDisplayWidth() + "x"
                + injector.getDisplayHeight() + " @" + injector.getDisplayDpi() + "dpi");

        final AudioStreamer audioStreamer = new AudioStreamer(audioPort);
        audioStreamer.start();

        // Loopback only: the PC reaches this through "adb forward"; the LAN never can.
        try (ServerSocket server = new ServerSocket(controlPort, 4, InetAddress.getLoopbackAddress())) {
            server.setReuseAddress(true);
            System.out.println("[EdgeFlowAgent] Control server listening on port " + controlPort);

            while (true) {
                try (Socket client = server.accept()) {
                    client.setTcpNoDelay(true);
                    System.out.println("[EdgeFlowAgent] Host connected: " + client.getRemoteSocketAddress());
                    handleClient(client, injector, audioStreamer);
                } catch (EOFException eof) {
                    System.out.println("[EdgeFlowAgent] Host disconnected.");
                } catch (IOException e) {
                    System.err.println("[EdgeFlowAgent] Session error: " + e.getMessage());
                }
            }
        } catch (IOException e) {
            System.err.println("[EdgeFlowAgent] Server bind failed: " + e.getMessage());
            System.exit(2);
        }
    }

    private static void handleClient(Socket client, InputInjector injector, AudioStreamer audioStreamer)
            throws IOException {
        DataInputStream in = new DataInputStream(client.getInputStream());
        DataOutputStream out = new DataOutputStream(client.getOutputStream());

        while (true) {
            int type = in.readUnsignedByte();
            switch (type) {
                case MSG_HELLO_REQ: {
                    int version = in.readInt();
                    out.writeByte(MSG_HELLO_ACK);
                    out.writeInt(injector.getDisplayWidth());
                    out.writeInt(injector.getDisplayHeight());
                    out.writeShort(injector.getDisplayDpi());
                    out.writeByte(Build.VERSION.SDK_INT & 0xFF);
                    out.writeByte(audioStreamer.isAudioAvailable() ? 1 : 0);
                    out.flush();
                    System.out.println("[EdgeFlowAgent] Handshake v" + version + " OK");
                    break;
                }
                case MSG_PING: {
                    long seqTs = in.readLong();
                    out.writeByte(MSG_PONG);
                    out.writeLong(seqTs);
                    out.writeLong(injector.getAverageInjectNs());
                    out.flush();
                    break;
                }
                case MSG_MOUSE_EVENT: {
                    int action = in.readUnsignedByte();
                    int x = in.readUnsignedShort();
                    int y = in.readUnsignedShort();
                    int buttonState = in.readUnsignedByte();
                    int actionButton = in.readUnsignedByte();
                    int scrollV = in.readShort();
                    int scrollH = in.readShort();
                    int metaState = in.readUnsignedShort();
                    in.readInt(); // seq
                    injector.injectMouse(action, x, y, buttonState, actionButton, scrollV, scrollH, metaState);
                    break;
                }
                case MSG_KEY_EVENT: {
                    int action = in.readUnsignedByte();
                    int keyCode = in.readUnsignedShort();
                    int scanCode = in.readUnsignedShort();
                    int metaState = in.readUnsignedShort();
                    int repeatCount = in.readUnsignedShort();
                    injector.injectKey(action, keyCode, scanCode, metaState, repeatCount);
                    break;
                }
                case MSG_AUDIO_CTRL: {
                    int enable = in.readUnsignedByte();
                    audioStreamer.setStreamingEnabled(enable != 0);
                    break;
                }
                case MSG_CLIPBOARD_SYNC: {
                    int len = in.readInt();
                    if (len > 0 && len <= 1048576) {
                        byte[] buf = new byte[len];
                        in.readFully(buf);
                    }
                    break;
                }
                default:
                    throw new IOException("Unknown message type: 0x" + Integer.toHexString(type));
            }
        }
    }
}
