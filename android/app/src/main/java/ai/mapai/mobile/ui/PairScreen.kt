package ai.mapai.mobile.ui

import ai.mapai.mobile.R
import ai.mapai.mobile.data.Pairing
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions

@Composable
fun PairScreen(error: String?, onPair: (Pairing) -> Unit) {
    val p = MapAi.colors
    var link by rememberSaveable { mutableStateOf("") }
    var problem by rememberSaveable { mutableStateOf(error) }
    fun submit(text: String) {
        val pairing = Pairing.parse(text)
        if (pairing == null) problem = "Mã không đúng. Hãy quét mã trong Map AI › Cài đặt › Điện thoại." else onPair(pairing)
    }
    val scanner = androidx.activity.compose.rememberLauncherForActivityResult(ScanContract()) { result ->
        result.contents?.let(::submit)
    }

    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .imePadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 28.dp, vertical = 36.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Spacer(Modifier.height(32.dp))
        Image(
            painterResource(R.drawable.ic_mapai),
            contentDescription = null,
            modifier = Modifier.size(88.dp).clip(RoundedCornerShape(22.dp)),
        )
        Spacer(Modifier.height(20.dp))
        Text("Kết nối với Map AI", style = MaterialTheme.typography.headlineSmall, color = p.ink)
        Spacer(Modifier.height(10.dp))
        Text(
            "Trên máy tính, mở Map AI › Cài đặt › Điện thoại, bật kết nối rồi quét mã QR hiện ra.",
            style = MaterialTheme.typography.bodyLarge,
            color = p.muted,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(28.dp))
        Button(
            onClick = {
                scanner.launch(
                    ScanOptions()
                        .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                        .setPrompt("Đưa mã QR trên máy tính vào khung")
                        .setBeepEnabled(false)
                        .setOrientationLocked(false),
                )
            },
            colors = ButtonDefaults.buttonColors(containerColor = p.action),
            shape = RoundedCornerShape(12.dp),
            modifier = Modifier.fillMaxWidth().height(52.dp),
        ) { Text("Quét mã QR", style = MaterialTheme.typography.titleMedium) }

        problem?.let {
            Spacer(Modifier.height(14.dp))
            Text(it, color = p.accent, style = MaterialTheme.typography.bodyMedium, textAlign = TextAlign.Center)
        }

        Spacer(Modifier.height(36.dp))
        Text("Hoặc dán liên kết ghép nối", style = MaterialTheme.typography.bodyMedium, color = p.faint)
        Spacer(Modifier.height(8.dp))
        Column(verticalArrangement = Arrangement.spacedBy(6.dp), horizontalAlignment = Alignment.End) {
            OutlinedTextField(
                value = link,
                onValueChange = { link = it; problem = null },
                placeholder = { Text("mapai://pair?…") },
                singleLine = true,
                shape = RoundedCornerShape(12.dp),
                colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = p.accent, unfocusedBorderColor = p.border),
                modifier = Modifier.fillMaxWidth(),
            )
            TextButton(onClick = { submit(link) }, enabled = link.isNotBlank()) { Text("Kết nối", color = p.accent) }
        }
    }
}
