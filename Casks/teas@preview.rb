# The newest build of main, from the rolling `preview` release (.github/workflows/package.yml).
# The file behind the URL changes on every push, so there is no version or checksum to pin.
cask "teas@preview" do
  version :latest
  sha256 :no_check

  url "https://github.com/4ch3los/teas/releases/download/preview/Teas-macos.dmg"
  name "Teas"
  desc "Voice and text chat client for TeamSpeak 3 servers"
  homepage "https://github.com/4ch3los/teas"

  depends_on macos: :monterey

  app "Teas.app"

  zap trash: [
    "~/Library/Application Support/Teas",
    "~/Library/Caches/Teas",
  ]

  caveats <<~EOS
    Preview builds are not notarised. If macOS blocks the first start, open
    System Settings > Privacy & Security and choose "Open Anyway".

    Teas updates itself. To update it with Homebrew instead:
      brew upgrade --cask --greedy teas@preview
  EOS
end
