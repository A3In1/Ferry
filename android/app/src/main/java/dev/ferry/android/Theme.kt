package dev.ferry.android

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** The one accent: white text on it stays readable in light and dark. */
val FerryBlue = Color(0xFF0071E3)
val FerryGreen = Color(0xFF34C759)

private val Light = lightColorScheme(
    primary = Color(0xFF0066CC), onPrimary = Color.White,
    primaryContainer = Color(0xFFDDEBFB), onPrimaryContainer = Color(0xFF1D1D1F),
    secondaryContainer = Color(0xFFDDEBFB), onSecondaryContainer = Color(0xFF1D1D1F),
    background = Color(0xFFF2F2F7), onBackground = Color(0xFF1D1D1F),
    surface = Color(0xFFF2F2F7), onSurface = Color(0xFF1D1D1F),
    surfaceVariant = Color(0xFFE3E3E8), onSurfaceVariant = Color(0xFF63636A),
    surfaceContainerLowest = Color.White, surfaceContainerLow = Color.White, surfaceContainer = Color.White,
    surfaceContainerHigh = Color.White, surfaceContainerHighest = Color(0xFFE3E3E8),
    outline = Color(0xFF8E8E93), outlineVariant = Color(0xFFDCDCE0), error = Color(0xFFD70015),
)

private val Dark = darkColorScheme(
    primary = Color(0xFF2997FF), onPrimary = Color.Black,
    primaryContainer = Color(0xFF0B2D4D), onPrimaryContainer = Color(0xFFF5F5F7),
    secondaryContainer = Color(0xFF12375C), onSecondaryContainer = Color(0xFFF5F5F7),
    background = Color.Black, onBackground = Color(0xFFF5F5F7),
    surface = Color.Black, onSurface = Color(0xFFF5F5F7),
    surfaceVariant = Color(0xFF2C2C2E), onSurfaceVariant = Color(0xFFA1A1A8),
    surfaceContainerLowest = Color(0xFF1C1C1E), surfaceContainerLow = Color(0xFF1C1C1E), surfaceContainer = Color(0xFF1C1C1E),
    surfaceContainerHigh = Color(0xFF2C2C2E), surfaceContainerHighest = Color(0xFF3A3A3C),
    outline = Color(0xFF8E8E93), outlineVariant = Color(0xFF38383A), error = Color(0xFFFF6961),
)

@Composable
fun FerryTheme(dark: Boolean = isSystemInDarkTheme(), content: @Composable () -> Unit) = MaterialTheme(
    colorScheme = if (dark) Dark else Light,
    shapes = Shapes(small = RoundedCornerShape(10.dp), medium = RoundedCornerShape(16.dp), large = RoundedCornerShape(20.dp)),
    content = content,
)

/** The row around it takes the tap; green when on, as on the design. */
@Composable
fun FerrySwitch(checked: Boolean, enabled: Boolean = true) = Switch(
    checked = checked, onCheckedChange = null, enabled = enabled,
    thumbContent = {}, // keeps the knob full size when off
    colors = SwitchDefaults.colors(
        checkedTrackColor = FerryGreen, checkedThumbColor = Color.White, checkedBorderColor = Color.Transparent,
        uncheckedTrackColor = MaterialTheme.colorScheme.surfaceContainerHighest, uncheckedThumbColor = Color.White, uncheckedBorderColor = Color.Transparent,
    ),
)

/** Line icons on a 24 grid, drawn for Ferry. */
object Icons {
    private fun icon(d: String, fill: Boolean = false) = ImageVector.Builder(defaultWidth = 24.dp, defaultHeight = 24.dp, viewportWidth = 24f, viewportHeight = 24f)
        .addPath(
            PathParser().parsePathString(d).toNodes(),
            fill = if (fill) SolidColor(Color.Black) else null,
            stroke = SolidColor(Color.Black), strokeLineWidth = 1.75f, strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round,
        ).build()

    val home = icon("M3 11l9-7 9 7M5 10v10h5v-6h4v6h5V10")
    val message = icon("M4 5h16v11H10l-5 4v-4H4z")
    val call = icon("M6 3h3l2 5-2.5 1.5a12 12 0 0 0 6 6L16 13l5 2v3a3 3 0 0 1-3 3A15 15 0 0 1 3 6a3 3 0 0 1 3-3z")
    val folder = icon("M3 6h6l2 2h10v11H3z")
    val camera = icon("M3 8h4l2-3h6l2 3h4v11H3zM12 10a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7z")
    val pointer = icon("M5 3l14 8-6 2-3 6z")
    val nearby = icon("M12 11a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3M8 16.5a6 6 0 0 1 0-8M16 8.5a6 6 0 0 1 0 8M5 19.5a10 10 0 0 1 0-14M19 5.5a10 10 0 0 1 0 14")
    val plus = icon("M12 5v14M5 12h14")
    val up = icon("M12 19V5M6 11l6-6 6 6")
    val down = icon("M12 5v14M6 13l6 6 6-6")
    val clipboard = icon("M8 5H5v16h14V5h-3M8 3h8v4H8z")
    val bell = icon("M6 16V11a6 6 0 0 1 12 0v5l2 2H4zM10 21h4")
    val moon = icon("M20 14A8.5 8.5 0 0 1 10 4a8.5 8.5 0 1 0 10 10z")
    val hotspot = icon("M9 8H7a4 4 0 0 0 0 8h3M15 16h2a4 4 0 0 0 0-8h-3M8 12h8")
    val sound = icon("M4 9v6h4l5 4V5L8 9zM16 9a4 4 0 0 1 0 6M18.5 6.5a8 8 0 0 1 0 11")
    val image = icon("M4 5h16v14H4zM4 16l5-5 4 4 3-2 4 4M15.5 9h.01")
    val link = icon("M10 14l4-4M8 11l-2 2a3.5 3.5 0 0 0 5 5l2-2M16 13l2-2a3.5 3.5 0 0 0-5-5l-2 2")
    val phone = icon("M7 3h10v18H7zM11 18h2")
    val shield = icon("M12 3l8 3v6c0 5-4 8-8 9-4-1-8-4-8-9V6z")
    val battery = icon("M3 8h15v8H3zM21 11v2")
    val chevron = icon("M9 6l6 6-6 6")
    val back = icon("M15 5l-7 7 7 7")
    val play = icon("M8 5v14l11-7z", fill = true)
    val next = icon("M5 6v12l9-6zM18 6v12", fill = true)
    val previous = icon("M19 6v12l-9-6zM6 6v12", fill = true)
    val quieter = icon("M4 9v6h4l5 4V5L8 9zM17 12h5")
    val louder = icon("M4 9v6h4l5 4V5L8 9zM17 12h5M19.5 9.5v5")
    val mute = icon("M4 9v6h4l5 4V5L8 9zM17 10l4 4M21 10l-4 4")
}

/** The picture on a drawn device's screen: a dusk sky over two hills. */
@Composable
private fun Wallpaper() = Canvas(Modifier.fillMaxSize()) {
    drawRect(Brush.verticalGradient(0f to Color(0xFF123A73), 0.38f to Color(0xFF2F74B8), 0.66f to Color(0xFF8FBFE0), 0.88f to Color(0xFFF4D9BE)))
    drawOval(Color(0xFF10325F), Offset(size.width * 0.4f, size.height * 0.83f), Size(size.width, size.height * 0.5f))
    drawOval(Color(0xFF071B38), Offset(-size.width * 0.35f, size.height * 0.8f), Size(size.width * 1.1f, size.height * 0.5f))
}

private val PHONES = setOf("android", "ios", "ipados")

/** A drawing of the paired device: a laptop, or a phone for phones and tablets. [width] is the laptop's. */
@Composable
fun DeviceArt(platform: String, width: Dp) {
    if (platform in PHONES) {
        val h = width * 0.62f
        val shape = RoundedCornerShape(h * 0.08f)
        Box(Modifier.size(h * 0.48f, h).clip(shape).background(Color(0xFF0B0B0D)).border(0.5.dp, Color(0xFF6E7075), shape).padding(h * 0.02f)) {
            Box(Modifier.fillMaxSize().clip(RoundedCornerShape(h * 0.06f))) { Wallpaper() }
        }
        return
    }
    Column(Modifier.width(width), horizontalAlignment = Alignment.CenterHorizontally) {
        val top = width * 0.035f
        Box(
            Modifier.size(width * 0.82f, width * 0.53f).clip(RoundedCornerShape(topStart = top, topEnd = top)).background(Color(0xFF0B0B0D))
                .padding(start = width * 0.016f, end = width * 0.016f, top = width * 0.016f, bottom = width * 0.03f),
        ) { Wallpaper() }
        Box(
            Modifier.fillMaxWidth().height(width * 0.03f)
                .clip(RoundedCornerShape(bottomStart = width * 0.03f, bottomEnd = width * 0.03f))
                .background(Brush.verticalGradient(listOf(Color(0xFFE3E4E7), Color(0xFFB4B6BB), Color(0xFF85878C)))),
            contentAlignment = Alignment.TopCenter,
        ) { Box(Modifier.size(width * 0.14f, width * 0.012f).background(Color(0xFF9A9CA1))) }
    }
}
