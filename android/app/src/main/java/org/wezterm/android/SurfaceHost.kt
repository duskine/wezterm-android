package org.wezterm.android

import android.view.Surface
import android.view.SurfaceHolder

class SurfaceHost {
    companion object {
        init {
            System.loadLibrary("wezterm_android")
        }

        @JvmStatic
        external fun nativeInitSurface(surface: Surface): Int

        @JvmStatic
        external fun nativeReleaseSurface()

        @JvmStatic
        external fun nativeResizeSurface(width: Int, height: Int)
    }

    private var initialized = false

    fun onSurfaceCreated(holder: SurfaceHolder) {
        val surface = holder.surface ?: return
        if (!initialized) {
            initialized = nativeInitSurface(surface) == 0
        }
    }

    fun onSurfaceChanged(holder: SurfaceHolder, width: Int, height: Int) {
        nativeResizeSurface(width, height)
    }

    fun onSurfaceDestroyed() {
        nativeReleaseSurface()
        initialized = false
    }
}
