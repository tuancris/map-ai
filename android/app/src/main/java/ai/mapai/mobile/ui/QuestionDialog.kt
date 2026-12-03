package ai.mapai.mobile.ui

import ai.mapai.mobile.data.Question
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties

fun questionHeading(question: Question) =
    if (question.kind == "ssh") "Agent muốn chạy lệnh trên máy chủ" else "Agent muốn chạy SQL"

/**
 * "Allow this command?" for the oldest waiting question. It cannot be
 * dismissed by tapping outside: the user must choose, like on the desktop.
 */
@Composable
fun QuestionDialog(question: Question, waiting: Int, onAnswer: (String) -> Unit) {
    val p = MapAi.colors
    AlertDialog(
        onDismissRequest = {},
        properties = DialogProperties(dismissOnBackPress = false, dismissOnClickOutside = false),
        title = { Text(questionHeading(question), style = MaterialTheme.typography.titleMedium) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                if (question.chatTitle.isNotBlank()) {
                    Text("Từ chat: ${question.chatTitle}", style = MaterialTheme.typography.bodySmall, color = p.muted)
                }
                Text(
                    (if (question.kind == "ssh") "Máy chủ: " else "CSDL: ") + question.target,
                    style = MaterialTheme.typography.bodyMedium,
                    color = p.ink,
                )
                if (question.kind == "db") {
                    if (question.readOnly) {
                        Text("Câu lệnh chỉ đọc (SELECT)", style = MaterialTheme.typography.bodySmall, color = p.success)
                    } else {
                        Text(
                            "Câu lệnh có thể thay đổi dữ liệu",
                            style = MaterialTheme.typography.bodySmall,
                            color = p.warning,
                        )
                    }
                }
                SelectionContainer {
                    Text(
                        question.command,
                        style = Mono,
                        color = p.ink,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 260.dp)
                            .background(p.codeBg, RoundedCornerShape(8.dp))
                            .verticalScroll(rememberScrollState())
                            .horizontalScroll(rememberScrollState())
                            .padding(10.dp),
                    )
                }
                if (waiting > 1) {
                    Text("Còn ${waiting - 1} lệnh khác đang chờ.", style = MaterialTheme.typography.bodySmall, color = p.faint)
                }
                if (question.kind == "db") {
                    TextButton(onClick = { onAnswer("allow_reads") }, modifier = Modifier.fillMaxWidth()) {
                        Text("Cho phép + tự chạy lệnh chỉ đọc trong chat này")
                    }
                }
            }
        },
        confirmButton = { Button(onClick = { onAnswer("allow") }) { Text("Cho phép") } },
        dismissButton = { OutlinedButton(onClick = { onAnswer("deny") }) { Text("Từ chối") } },
    )
}
