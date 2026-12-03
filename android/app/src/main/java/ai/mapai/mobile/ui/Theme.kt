package ai.mapai.mobile.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/** Same palette as the desktop app (`src/design.rs`). */
@Immutable
data class Palette(
    val ink: Color,
    val muted: Color,
    val faint: Color,
    val accent: Color,
    val action: Color,
    val canvas: Color,
    val side: Color,
    val card: Color,
    val border: Color,
    val bubble: Color,
    val codeBg: Color,
    val success: Color,
    val warning: Color,
)

private val Dark = Palette(
    ink = Color(0xFFE7E7E7),
    muted = Color(0xFFB9B9B9),
    faint = Color(0xFF8E8E8E),
    accent = Color(0xFFFF9E86),
    action = Color(0xFFB34431),
    canvas = Color(0xFF191919),
    side = Color(0xFF212121),
    card = Color(0xFF2D2D2D),
    border = Color(0xFF383838),
    bubble = Color(0xFF2A2A2A),
    codeBg = Color(0xFF232323),
    success = Color(0xFF7BC59A),
    warning = Color(0xFFE0B070),
)

private val Light = Palette(
    ink = Color(0xFF252628),
    muted = Color(0xFF57595E),
    faint = Color(0xFF717378),
    accent = Color(0xFFAD412D),
    action = Color(0xFFAE412D),
    canvas = Color(0xFFFDFDFD),
    side = Color(0xFFF7F7F8),
    card = Color(0xFFFFFFFF),
    border = Color(0xFFE2E3E5),
    bubble = Color(0xFFF0F0F1),
    codeBg = Color(0xFFF4F5F6),
    success = Color(0xFF236447),
    warning = Color(0xFF86551D),
)

val LocalPalette = staticCompositionLocalOf { Dark }

object MapAi {
    val colors: Palette @Composable get() = LocalPalette.current
}

@Composable
fun MapAiTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val p = if (dark) Dark else Light
    val scheme = if (dark) {
        darkColorScheme(
            primary = p.action, onPrimary = Color.White, secondary = p.accent,
            background = p.canvas, onBackground = p.ink, surface = p.canvas, onSurface = p.ink,
            surfaceVariant = p.card, onSurfaceVariant = p.muted, outline = p.border,
            surfaceContainer = p.side, surfaceContainerHigh = p.card, error = p.accent,
        )
    } else {
        lightColorScheme(
            primary = p.action, onPrimary = Color.White, secondary = p.accent,
            background = p.canvas, onBackground = p.ink, surface = p.canvas, onSurface = p.ink,
            surfaceVariant = p.bubble, onSurfaceVariant = p.muted, outline = p.border,
            surfaceContainer = p.side, surfaceContainerHigh = p.card, error = p.accent,
        )
    }
    val base = Typography()
    val typography = base.copy(
        titleLarge = base.titleLarge.copy(fontWeight = FontWeight.SemiBold, fontSize = 20.sp),
        titleMedium = base.titleMedium.copy(fontWeight = FontWeight.SemiBold, fontSize = 16.sp),
        bodyLarge = base.bodyLarge.copy(fontSize = 15.sp, lineHeight = 22.sp),
        bodyMedium = base.bodyMedium.copy(fontSize = 14.sp, lineHeight = 20.sp),
    )
    CompositionLocalProvider(LocalPalette provides p) {
        MaterialTheme(colorScheme = scheme, typography = typography, content = content)
    }
}

val Mono = TextStyle(fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace, fontSize = 12.5.sp, lineHeight = 18.sp)
