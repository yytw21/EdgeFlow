package com.edgeflow.agent;

import android.hardware.input.InputManager;
import android.os.SystemClock;
import android.view.Display;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.lang.reflect.Method;

public final class InputInjector {
    public static final int INJECT_MODE_ASYNC = 0;

    private final Object inputManagerInstance;
    private final Method injectInputEventMethod;
    private final UhidMouse uhidMouse = new UhidMouse();

    private final MotionEvent.PointerProperties[] pointerProps;
    private final MotionEvent.PointerCoords[] pointerCoords;

    private long mouseDownTime = 0;
    private int currentButtonState = 0;
    private final long[] keyDownTimes = new long[512];

    private int displayWidth = 1080;
    private int displayHeight = 2400;
    private int displayDpi = 480;

    private long totalInjectNs = 0;
    private long injectCount = 0;

    public InputInjector() throws Exception {
        Object im = null;
        Method inject = null;

        // Android 14+ (API 34..37) moved getInstance() & injectInputEvent to InputManagerGlobal
        try {
            Class<?> imgClass = Class.forName("android.hardware.input.InputManagerGlobal");
            Method getInstance = imgClass.getDeclaredMethod("getInstance");
            getInstance.setAccessible(true);
            im = getInstance.invoke(null);
            inject = imgClass.getMethod("injectInputEvent", InputEvent.class, int.class);
        } catch (Throwable ignored) {
            // Fallback for Android 13 and below
            Method getInstance = InputManager.class.getDeclaredMethod("getInstance");
            getInstance.setAccessible(true);
            im = getInstance.invoke(null);
            inject = InputManager.class.getMethod("injectInputEvent", InputEvent.class, int.class);
        }

        this.inputManagerInstance = im;
        this.injectInputEventMethod = inject;
        this.injectInputEventMethod.setAccessible(true);

        this.pointerProps = new MotionEvent.PointerProperties[]{new MotionEvent.PointerProperties()};
        this.pointerProps[0].id = 0;
        this.pointerProps[0].toolType = MotionEvent.TOOL_TYPE_MOUSE;

        this.pointerCoords = new MotionEvent.PointerCoords[]{new MotionEvent.PointerCoords()};

        queryDisplayInfo();
        uhidMouse.open();
    }

    private void queryDisplayInfo() {
        try {
            Class<?> dmgClass = Class.forName("android.hardware.display.DisplayManagerGlobal");
            Method getInstance = dmgClass.getDeclaredMethod("getInstance");
            Object dmg = getInstance.invoke(null);
            Method getDisplayInfo = dmgClass.getMethod("getDisplayInfo", int.class);
            Object info = getDisplayInfo.invoke(dmg, Display.DEFAULT_DISPLAY);
            if (info != null) {
                Class<?> infoClass = info.getClass();
                int w = infoClass.getField("logicalWidth").getInt(info);
                int h = infoClass.getField("logicalHeight").getInt(info);
                int dpi = infoClass.getField("logicalDensityDpi").getInt(info);
                if (w > 0 && h > 0) {
                    this.displayWidth = w;
                    this.displayHeight = h;
                    this.displayDpi = dpi > 0 ? dpi : 480;
                }
            }
        } catch (Throwable t) {
            System.err.println("[InputInjector] DisplayManagerGlobal fallback: " + t);
        }
    }

    public int getDisplayWidth() {
        return displayWidth;
    }

    public int getDisplayHeight() {
        return displayHeight;
    }

    public int getDisplayDpi() {
        return displayDpi;
    }

    public long getAverageInjectNs() {
        return injectCount == 0 ? 0 : (totalInjectNs / injectCount);
    }

    private boolean inject(InputEvent event) {
        long t0 = System.nanoTime();
        try {
            Boolean ok = (Boolean) injectInputEventMethod.invoke(inputManagerInstance, event, INJECT_MODE_ASYNC);
            long dt = System.nanoTime() - t0;
            totalInjectNs += dt;
            injectCount++;
            return ok != null && ok;
        } catch (Throwable t) {
            return false;
        }
    }

    public void injectMouse(int action, int x, int y, int buttonState, int actionButton,
                            int scrollV, int scrollH, int metaState) {
        if (uhidMouse.isReady()) {
            if (action == 5) {
                uhidMouse.resetPosition();
                return;
            }
            uhidMouse.sendState(x, y, buttonState, action == 4 ? scrollV : 0);
            return;
        }
        long now = SystemClock.uptimeMillis();
        int androidMeta = mapMetaState(metaState);
        int androidButtons = mapButtonState(buttonState);
        int androidActionBtn = mapButtonState(actionButton);

        pointerCoords[0].clear();
        pointerCoords[0].x = x;
        pointerCoords[0].y = y;
        pointerCoords[0].pressure = (androidButtons != 0) ? 1.0f : 0.0f;
        pointerCoords[0].size = 1.0f;

        if (action == 4) {
            // ACTION_SCROLL
            pointerCoords[0].setAxisValue(MotionEvent.AXIS_VSCROLL, scrollV / 120.0f);
            pointerCoords[0].setAxisValue(MotionEvent.AXIS_HSCROLL, scrollH / 120.0f);
            MotionEvent ev = MotionEvent.obtain(
                    mouseDownTime > 0 ? mouseDownTime : now,
                    now,
                    MotionEvent.ACTION_SCROLL,
                    1, pointerProps, pointerCoords,
                    androidMeta, androidButtons,
                    1.0f, 1.0f, 0, 0,
                    InputDevice.SOURCE_MOUSE, 0
            );
            inject(ev);
            ev.recycle();
            return;
        }

        if (action == 5) {
            // ACTION_HOVER_EXIT
            MotionEvent ev = MotionEvent.obtain(
                    now, now, MotionEvent.ACTION_HOVER_EXIT,
                    1, pointerProps, pointerCoords,
                    androidMeta, 0, 1.0f, 1.0f, 0, 0,
                    InputDevice.SOURCE_MOUSE, 0
            );
            inject(ev);
            ev.recycle();
            currentButtonState = 0;
            return;
        }

        if (action == 1) {
            // Button pressed
            boolean wasEmpty = (currentButtonState == 0);
            currentButtonState = androidButtons;
            if (wasEmpty) {
                mouseDownTime = now;
                MotionEvent downEv = MotionEvent.obtain(
                        mouseDownTime, now, MotionEvent.ACTION_DOWN,
                        1, pointerProps, pointerCoords,
                        androidMeta, androidButtons, 1.0f, 1.0f, 0, 0,
                        InputDevice.SOURCE_MOUSE, 0
                );
                inject(downEv);
                downEv.recycle();
            }
            if (androidActionBtn != 0) {
                MotionEvent pressEv = MotionEvent.obtain(
                        mouseDownTime, now, MotionEvent.ACTION_BUTTON_PRESS,
                        1, pointerProps, pointerCoords,
                        androidMeta, androidButtons, 1.0f, 1.0f, 0, 0,
                        InputDevice.SOURCE_MOUSE, 0
                );
                // Set actionButton via reflection (API 23+)
                setActionButton(pressEv, androidActionBtn);
                inject(pressEv);
                pressEv.recycle();
            }
            return;
        }

        if (action == 3) {
            // Button released
            if (androidActionBtn != 0) {
                MotionEvent relEv = MotionEvent.obtain(
                        mouseDownTime, now, MotionEvent.ACTION_BUTTON_RELEASE,
                        1, pointerProps, pointerCoords,
                        androidMeta, androidButtons, 1.0f, 1.0f, 0, 0,
                        InputDevice.SOURCE_MOUSE, 0
                );
                setActionButton(relEv, androidActionBtn);
                inject(relEv);
                relEv.recycle();
            }
            currentButtonState = androidButtons;
            if (androidButtons == 0) {
                MotionEvent upEv = MotionEvent.obtain(
                        mouseDownTime, now, MotionEvent.ACTION_UP,
                        1, pointerProps, pointerCoords,
                        androidMeta, 0, 1.0f, 1.0f, 0, 0,
                        InputDevice.SOURCE_MOUSE, 0
                );
                inject(upEv);
                upEv.recycle();
                // Re-enter hover state immediately
                MotionEvent hoverEv = MotionEvent.obtain(
                        now, now, MotionEvent.ACTION_HOVER_MOVE,
                        1, pointerProps, pointerCoords,
                        androidMeta, 0, 1.0f, 1.0f, 0, 0,
                        InputDevice.SOURCE_MOUSE, 0
                );
                inject(hoverEv);
                hoverEv.recycle();
            }
            return;
        }

        // action == 0 (HOVER_MOVE) or action == 2 (MOVE)
        int motionAction = (androidButtons != 0) ? MotionEvent.ACTION_MOVE : MotionEvent.ACTION_HOVER_MOVE;
        long downT = (androidButtons != 0 && mouseDownTime > 0) ? mouseDownTime : now;
        MotionEvent ev = MotionEvent.obtain(
                downT, now, motionAction,
                1, pointerProps, pointerCoords,
                androidMeta, androidButtons, 1.0f, 1.0f, 0, 0,
                InputDevice.SOURCE_MOUSE, 0
        );
        inject(ev);
        ev.recycle();
    }

    public void injectKey(int action, int keyCode, int scanCode, int metaState, int repeatCount) {
        if (keyCode <= 0) return;
        long now = SystemClock.uptimeMillis();
        int androidAction = (action == 0) ? KeyEvent.ACTION_DOWN : KeyEvent.ACTION_UP;
        int idx = keyCode < keyDownTimes.length ? keyCode : 0;
        if (androidAction == KeyEvent.ACTION_DOWN && repeatCount == 0) {
            keyDownTimes[idx] = now;
        }
        long downT = keyDownTimes[idx] > 0 ? keyDownTimes[idx] : now;

        KeyEvent ev = new KeyEvent(
                downT, now, androidAction, keyCode, repeatCount,
                mapMetaState(metaState),
                KeyCharacterMap.VIRTUAL_KEYBOARD,
                scanCode,
                0,
                InputDevice.SOURCE_KEYBOARD
        );
        inject(ev);
    }

    private static void setActionButton(MotionEvent ev, int button) {
        try {
            Method m = MotionEvent.class.getMethod("setActionButton", int.class);
            m.invoke(ev, button);
        } catch (Throwable ignored) {
        }
    }

    private static int mapButtonState(int mask) {
        int out = 0;
        if ((mask & 1) != 0) out |= MotionEvent.BUTTON_PRIMARY;
        if ((mask & 2) != 0) out |= MotionEvent.BUTTON_SECONDARY;
        if ((mask & 4) != 0) out |= MotionEvent.BUTTON_TERTIARY;
        if ((mask & 8) != 0) out |= MotionEvent.BUTTON_BACK;
        if ((mask & 16) != 0) out |= MotionEvent.BUTTON_FORWARD;
        return out;
    }

    private static int mapMetaState(int mask) {
        int out = 0;
        if ((mask & 1) != 0) out |= KeyEvent.META_SHIFT_ON | KeyEvent.META_SHIFT_LEFT_ON;
        if ((mask & 2) != 0) out |= KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON;
        if ((mask & 4) != 0) out |= KeyEvent.META_ALT_ON | KeyEvent.META_ALT_LEFT_ON;
        if ((mask & 8) != 0) out |= KeyEvent.META_META_ON | KeyEvent.META_META_LEFT_ON;
        return out;
    }
}
