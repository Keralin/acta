cask "acta" do
  version "0.1.4"
  sha256 "85540ff5d250f30a831f344e93ed8c87484ffcb49f1f72b4abc454dc94191d32"

  url "https://github.com/edunavajas/acta/releases/download/v#{version}/acta-#{version}-macos-arm64.zip"
  name "acta"
  desc "Grabador de reuniones local: transcribe en tu Mac y redacta el acta"
  homepage "https://github.com/edunavajas/acta"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on macos: ">= :sonoma"

  app "acta.app"

  zap trash: [
    "~/Library/Application Support/acta",
    "~/Library/Caches/com.edunavajas.acta",
    "~/Library/Preferences/com.edunavajas.acta.plist",
    "~/Library/WebKit/com.edunavajas.acta",
  ]

  caveats <<~EOS
    acta se distribuye sin firmar ni notarizar, así que macOS la bloqueará la primera vez.
    Para abrirla: Ajustes del Sistema › Privacidad y seguridad › "Abrir igualmente".
    Alternativa en terminal:
      xattr -dr com.apple.quarantine "#{appdir}/acta.app"
  EOS
end
