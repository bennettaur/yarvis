// Asks for the microphone on the side panel's behalf (see listen.js). The answer
// covers the whole extension.

const status = document.getElementById("status");

try {
  const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  for (const track of stream.getTracks()) track.stop();
  status.textContent = "Done. Go back to your meeting and press Listen again.";
} catch (error) {
  status.textContent = `Chrome didn't allow the microphone (${error.message}). Allow it from the icon in the address bar and reload this page, or untick "Include my microphone" in the side panel.`;
}
