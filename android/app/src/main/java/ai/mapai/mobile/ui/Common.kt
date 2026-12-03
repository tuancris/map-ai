package ai.mapai.mobile.ui

import ai.mapai.mobile.data.Phase
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp

/** Dot + text telling whether the computer is reachable. */
@Composable
fun ConnectionLine(phase: Phase, computer: String?) {
    val p = MapAi.colors
    val (color, text) = when (phase) {
        Phase.Online -> p.success to (computer ?: "Đã kết nối")
        Phase.Connecting, Phase.Idle -> p.faint to "Đang kết nối…"
        Phase.Offline -> p.warning to "Mất kết nối, đang thử lại…"
        Phase.Unauthorized -> p.accent to "Mã ghép nối đã đổi, hãy quét lại"
    }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        Box(Modifier.size(7.dp).background(color, CircleShape))
        Text(text, style = MaterialTheme.typography.bodySmall, color = color)
    }
}

/** Pill such as "Claude" or "3 đang chờ". */
@Composable
fun Tag(text: String, color: Color = MapAi.colors.muted, background: Color = MapAi.colors.bubble) {
    Text(
        text,
        style = MaterialTheme.typography.labelSmall,
        color = color,
        modifier = Modifier
            .background(background, RoundedCornerShape(6.dp))
            .padding(horizontal = 7.dp, vertical = 2.dp),
    )
}

/** Three pulsing dots while the agent has not written anything yet. */
@Composable
fun TypingDots(modifier: Modifier = Modifier) {
    val transition = rememberInfiniteTransition(label = "typing")
    Row(modifier, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        repeat(3) { index ->
            val alpha by transition.animateFloat(
                initialValue = 0.25f,
                targetValue = 1f,
                animationSpec = infiniteRepeatable(tween(520, delayMillis = index * 160), RepeatMode.Reverse),
                label = "dot$index",
            )
            Box(Modifier.size(7.dp).alpha(alpha).background(MapAi.colors.muted, CircleShape))
        }
    }
}
