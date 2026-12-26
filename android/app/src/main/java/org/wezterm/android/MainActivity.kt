package org.wezterm.android

import android.app.Activity
import android.os.Bundle
import android.view.SurfaceHolder
import android.view.WindowManager

class MainActivity : Activity() {
    private lateinit var host: SurfaceHost

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        host = SurfaceHost()
        val view = android.view.SurfaceView(this).apply {
            holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    host.onSurfaceCreated(holder)
                }

                override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                    host.onSurfaceChanged(holder, width, height)
                }

                override fun surfaceDestroyed(holder: SurfaceHolder) {
                    host.onSurfaceDestroyed()
                }
            })
        }
        setContentView(view)
    }
}
