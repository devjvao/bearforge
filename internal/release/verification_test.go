package release

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"go.yaml.in/yaml/v3"
)

func TestWorkflowPublishesOnlyAuthenticatedFiles(t *testing.T) {
	type step struct {
		ID, Name, Uses, Run string
		Env, With           map[string]string
	}
	var workflow struct {
		Jobs struct{ Release struct{ Steps []step } }
	}
	raw, err := os.ReadFile("../../.github/workflows/release.yml")
	if err != nil {
		t.Fatal(err)
	}
	if err := yaml.Unmarshal(raw, &workflow); err != nil {
		t.Fatal(err)
	}
	var verify, retain, publish step
	for _, s := range workflow.Jobs.Release.Steps {
		switch {
		case s.ID == "verified":
			verify = s
		case strings.HasPrefix(s.Uses, "actions/upload-artifact@"):
			retain = s
		case s.Name == "Publish verified artifacts":
			publish = s
		}
	}
	const list = "${{ steps.verified.outputs.paths }}"
	if verify.Run != "bash .github/scripts/stage-release.sh" || publish.Run != "bash .github/scripts/publish-release.sh" || retain.With["path"] != list || publish.Env["RELEASE_PATHS"] != list {
		t.Fatal("retained and published releases must consume the verified file list")
	}
}

func TestReleaseScripts(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("release workflow uses Bash, jq and shasum on macOS")
	}
	if _, err := exec.LookPath("jq"); err != nil {
		if os.Getenv("GITHUB_ACTIONS") == "true" {
			t.Fatal(err)
		}
		t.Skip("release workflow tests require jq")
	}
	const installer = "bearforge-desktop_1.2.3_windows_amd64_setup.exe"
	const sbom = "bearforge-desktop_1.2.3_windows_amd64.sbom.cdx.json"
	const certificate = "bearforge-desktop_1.2.3_windows_amd64.cer"
	const commit = "1234567890123456789012345678901234567890"
	scripts, err := filepath.Abs("../../.github/scripts")
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, stageFailure, publishFailure string
		cliOnly                            bool
	}{
		{name: "combined release"},
		{name: "CLI-only release", cliOnly: true},
		{name: "missing installer", stageFailure: "missing"},
		{name: "missing certificate", stageFailure: "missing certificate"},
		{name: "unexpected desktop asset", stageFailure: "extra"},
		{name: "extra certificate", stageFailure: "extra certificate"},
		{name: "changed installer", stageFailure: "altered"},
		{name: "changed certificate", stageFailure: "altered certificate"},
		{name: "attested digest under a different filename", stageFailure: "misnamed"},
		{name: "duplicate CLI checksum entry", stageFailure: "duplicate"},
		{name: "changed staged file", publishFailure: "changed"},
		{name: "incomplete draft", publishFailure: "incomplete"},
		{name: "existing draft", publishFailure: "existing"},
		{name: "tag moved after upload", publishFailure: "tag"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			dist := filepath.Join(dir, "dist")
			runner := filepath.Join(dir, "runner temp")
			desktop := filepath.Join(runner, "bearforge-desktop-download")
			verified := filepath.Join(runner, "bearforge-verified")
			for _, path := range []string{dist, desktop} {
				if err := os.MkdirAll(path, 0700); err != nil {
					t.Fatal(err)
				}
			}
			write := func(path, body string) {
				t.Helper()
				if err := os.WriteFile(path, []byte(body), 0600); err != nil {
					t.Fatal(err)
				}
			}
			read := func(path string) string {
				t.Helper()
				body, err := os.ReadFile(path)
				if err != nil {
					t.Fatal(err)
				}
				return string(body)
			}
			version, tag := "1.2.3", "v1.2.3"
			if tc.cliOnly {
				version, tag = "", "v1.2.3-rc.1"
			}
			checksums := fmt.Sprintf("%x  archive.zip\n", sha256.Sum256([]byte("original")))
			if tc.stageFailure == "duplicate" {
				checksums += checksums
			}
			write(filepath.Join(dist, "checksums.txt"), checksums)
			write(filepath.Join(dist, "archive.zip"), "original")
			write(filepath.Join(dist, "foreign.zip"), "outside signed set")
			if !tc.cliOnly {
				if tc.stageFailure != "missing" {
					contents := "installer"
					if tc.stageFailure == "altered" {
						contents = "altered installer"
					}
					write(filepath.Join(desktop, installer), contents)
				}
				write(filepath.Join(desktop, sbom), "SBOM")
				if tc.stageFailure != "missing certificate" {
					contents := "public certificate"
					if tc.stageFailure == "altered certificate" {
						contents = "altered certificate"
					}
					write(filepath.Join(desktop, certificate), contents)
				}
				if tc.stageFailure == "extra" {
					write(filepath.Join(desktop, ".extra"), "unexpected")
				}
				if tc.stageFailure == "extra certificate" {
					write(filepath.Join(desktop, "other.cer"), "unexpected certificate")
				}
			}
			output := filepath.Join(runner, "output")
			draft := filepath.Join(runner, "draft")
			published := filepath.Join(runner, "published")
			remoteAssets := filepath.Join(runner, "remote-assets.json")
			captured := filepath.Join(runner, "arguments")
			run := func(script string, env ...string) ([]byte, error) {
				t.Helper()
				cmd := exec.CommandContext(t.Context(), "bash", "-c", releaseServiceStubs+"\nsource \"$1\"", "test", filepath.Join(scripts, script))
				cmd.Dir = dir
				cmd.Env = append(os.Environ(), "RUNNER_TEMP="+runner, "GITHUB_OUTPUT="+output,
					"RELEASE_TAG="+tag, "GITHUB_REF=refs/tags/"+tag, "RELEASE_COMMIT="+commit, "DESKTOP_VERSION="+version,
					"GH_REPO=owner/repo", "SIGNING_IDENTITY=expected-signer", "DRAFT="+draft, "PUBLISHED="+published,
					"REMOTE_ASSETS="+remoteAssets, "CAPTURE_ARGS="+captured, "PUBLISH_FAILURE="+tc.publishFailure)
				cmd.Env = append(cmd.Env, "STAGE_FAILURE="+tc.stageFailure)
				cmd.Env = append(cmd.Env, env...)
				return cmd.CombinedOutput()
			}
			result, err := run("stage-release.sh")
			if tc.stageFailure != "" {
				messages := map[string]string{
					"missing":             "Expected exactly 3 Windows release files",
					"missing certificate": "Expected exactly 3 Windows release files",
					"extra":               "Expected exactly 3 Windows release files",
					"extra certificate":   "Expected exactly 3 Windows release files",
					"altered":             "Windows provenance verification failed: " + installer,
					"altered certificate": "Windows provenance verification failed: " + certificate,
					"misnamed":            "Windows provenance verification failed",
					"duplicate":           "Duplicate release file",
				}
				if err == nil || !strings.Contains(string(result), messages[tc.stageFailure]) {
					t.Fatalf("stage accepted %s input: %s", tc.stageFailure, result)
				}
				if _, err := os.Stat(output); !os.IsNotExist(err) {
					t.Fatalf("stage emitted paths for rejected input: %v", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("stage: %v\n%s", err, result)
			}
			names := []string{"archive.zip"}
			if !tc.cliOnly {
				names = append(names, certificate, sbom, installer)
			}
			var checksumList strings.Builder
			for _, name := range names {
				fmt.Fprintf(&checksumList, "%x  %s\n", sha256.Sum256([]byte(read(filepath.Join(verified, name)))), name)
			}
			if got := read(filepath.Join(verified, "checksums.txt")); got != checksumList.String() {
				t.Fatalf("incorrect signed checksum list: %q", got)
			}
			names = append(names, "checksums.txt", "checksums.txt.sigstore.json")
			var paths []string
			var assets []map[string]string
			for _, name := range names {
				path := filepath.Join(verified, name)
				paths = append(paths, path)
				assets = append(assets, map[string]string{
					"name": name, "state": "uploaded", "digest": fmt.Sprintf("sha256:%x", sha256.Sum256([]byte(read(path)))),
				})
			}
			list := strings.Join(paths, "\n")
			if got := read(output); got != "paths<<EOF\n"+list+"\nEOF\n" {
				t.Fatalf("incorrect retained asset list: %q", got)
			}
			write(filepath.Join(verified, "late.zip"), "appeared after verification")
			write(filepath.Join(dist, "archive.zip"), "changed outside the verified copy")
			if read(paths[0]) != "original" {
				t.Fatal("verified snapshot changed with the build directory")
			}
			switch tc.publishFailure {
			case "incomplete":
				assets = assets[:len(assets)-1]
			case "existing":
				write(draft, "already present")
			case "changed":
				write(paths[0], "changed after signing")
			}
			encoded, err := json.Marshal(assets)
			if err != nil {
				t.Fatal(err)
			}
			write(remoteAssets, string(encoded))
			result, err = run("publish-release.sh", "RELEASE_PATHS="+list)
			if tc.publishFailure != "" {
				messages := map[string]string{
					"changed":    "Staged assets changed before upload",
					"incomplete": "Draft asset inventory differs",
					"existing":   "A draft or published release already exists",
					"tag":        "The remote release tag no longer identifies the built commit",
				}
				if err == nil || !strings.Contains(string(result), messages[tc.publishFailure]) {
					t.Fatalf("published despite %s: %s", tc.publishFailure, result)
				}
				if _, err := os.Stat(published); !os.IsNotExist(err) {
					t.Fatalf("draft published despite %s: %v", tc.publishFailure, err)
				}
				if (tc.publishFailure == "incomplete" || tc.publishFailure == "tag") && read(draft) != "" {
					t.Fatal("expected an unpublished draft from this attempt")
				}
				return
			}
			if err != nil {
				t.Fatalf("publish: %v\n%s", err, result)
			}
			if read(published) != tag+"\n" || read(captured) != list+"\n" {
				t.Fatal("published release received the wrong tag or asset list")
			}
		})
	}
}

const releaseServiceStubs = `
cosign() {
  case "$1" in
    sign-blob) release_sha256 "$5" > "$4" ;;
    verify-blob) test "$(release_sha256 "${@: -1}")" = "$(cat "$3")" ;;
    *) return 1 ;;
  esac
}
git() {
  test "$1" = ls-remote || return 1
  sha=$RELEASE_COMMIT
  if [[ "$PUBLISH_FAILURE" == tag && -f "$DRAFT" ]]; then
    sha=9999999999999999999999999999999999999999
  fi
  printf '%s\t%s\n' "$sha" "$GITHUB_REF"
}
gh() {
  case "$1/$2" in
    attestation/verify)
      [[ "$*" == *"--signer-workflow owner/repo/.github/workflows/release.yml"* && "$*" == *"--source-ref $GITHUB_REF"* && "$*" == *"--source-digest $RELEASE_COMMIT"* ]] || return 1
      case "$3" in
        *_setup.exe) test "$(cat "$3")" = installer || return 1 ;;
        *.sbom.cdx.json) test "$(cat "$3")" = SBOM || return 1 ;;
        *.cer) test "$(cat "$3")" = 'public certificate' || return 1 ;;
        *) return 1 ;;
      esac
      file=$3
      name=${file##*/}
      digest=$(release_sha256 "$file")
      if [[ "$STAGE_FAILURE" == misnamed ]]; then
        printf '[{"verificationResult":{"statement":{"subject":[{"name":"%s","digest":{"sha256":"other"}},{"name":"different-name","digest":{"sha256":"%s"}}]}}}]\n' "$name" "$digest"
      else
        printf '[{"verificationResult":{"statement":{"subject":[{"name":"%s","digest":{"sha256":"%s"}}]}}}]\n' "$name" "$digest"
      fi ;;
    release/create)
      shift 3
      [[ "$*" == *"--draft"* && "$*" == *"--verify-tag"* && ! -f "$DRAFT" ]] || return 1
      for arg in "$@"; do
        [[ "$arg" == --* ]] && break
        printf '%s\n' "$arg"
      done > "$CAPTURE_ARGS"
      touch "$DRAFT" ;;
    api/--method)
      [[ "$3" == PATCH && "$4" == repos/owner/repo/releases/42 && "$5" == --field && "$6" == draft=false &&
         "$7" == --raw-field && "$8" == "tag_name=$RELEASE_TAG" ]] || return 1
      printf '%s\n' "$RELEASE_TAG" > "$PUBLISHED"
      printf '{"tag_name":"%s","draft":false,"id":42,"html_url":"https://example.org/released"}\n' "$RELEASE_TAG" ;;
    api/--paginate)
      case "$3" in
        repos/owner/repo/releases\?*)
          if [[ -f "$DRAFT" ]]; then
            printf '[{"tag_name":"%s","draft":true,"id":42}]\n' "$RELEASE_TAG"
          else
            printf '[]\n'
          fi ;;
        repos/owner/repo/releases/42/assets\?*) cat "$REMOTE_ASSETS" ;;
        *) return 1 ;;
      esac ;;
    *) return 1 ;;
  esac
}
`

func TestPublishedVerificationCommands(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX verification instructions")
	}
	shell, err := exec.LookPath("sh")
	if err != nil {
		t.Fatal(err)
	}
	read := func(name string) string {
		t.Helper()
		b, err := os.ReadFile(filepath.Join("..", "..", name))
		if err != nil {
			t.Fatal(err)
		}
		return strings.ReplaceAll(string(b), "\r\n", "\n")
	}
	fenced := func(document string) string {
		t.Helper()
		_, block, ok := strings.Cut(document, "```sh\n")
		if !ok {
			t.Fatal("verification code block missing")
		}
		block, _, ok = strings.Cut(block, "\n```")
		if !ok || !strings.Contains(block, "cosign verify-blob") {
			t.Fatal("incomplete verification code block")
		}
		return block
	}
	guide := fenced(read("docs/releases.md"))
	generate := exec.Command(shell, "../../.github/scripts/release-notes.sh")
	generate.Env = append(os.Environ(), "RELEASE_TAG=v0.2.0", "DESKTOP_VERSION=0.2.0", "SIGNING_IDENTITY=expected-signer")
	notes, err := generate.Output()
	if err != nil {
		t.Fatalf("generate notes: %v", err)
	}
	if !strings.Contains(string(notes), "bearforge-desktop_0.2.0_windows_amd64_setup.exe") {
		t.Fatal("release notes omit the desktop installer filename")
	}
	if !strings.Contains(string(notes), "bearforge-desktop_0.2.0_windows_amd64.cer") || !strings.Contains(string(notes), "self-signed") {
		t.Fatal("release notes omit the self-signed desktop certificate")
	}
	generate = exec.Command(shell, "../../.github/scripts/release-notes.sh")
	generate.Env = append(os.Environ(), "RELEASE_TAG=v0.2.0-rc.1", "DESKTOP_VERSION=", "SIGNING_IDENTITY=expected-signer")
	cliOnlyNotes, err := generate.Output()
	if err != nil {
		t.Fatalf("generate CLI-only notes: %v", err)
	}
	if strings.Contains(string(cliOnlyNotes), "bearforge-desktop_") {
		t.Fatal("CLI-only release notes advertise desktop assets")
	}
	blocks := make(map[string]string)
	for source, snippet := range map[string]string{"guide": guide, "notes": fenced(string(notes))} {
		for _, checker := range []string{"sha256sum --check -", "shasum -a 256 -c -"} {
			utility := strings.Fields(checker)[0]
			if _, err := exec.LookPath(utility); err == nil {
				blocks[source+"/"+utility] = strings.ReplaceAll(snippet, "sha256sum --check -", checker)
			}
		}
	}
	if len(blocks) == 0 {
		t.Fatal("no SHA-256 checker available")
	}
	for name, block := range blocks {
		t.Run(name, func(t *testing.T) {
			const archive = "bearforge_0.2.0_linux_amd64.tar.gz"
			for _, tc := range []struct {
				name                      string
				validSignature, hasTarget bool
				duplicate                 bool
			}{
				{name: "valid", validSignature: true, hasTarget: true},
				{name: "bad signature", hasTarget: true},
				{name: "missing archive", validSignature: true},
				{name: "duplicate entry", validSignature: true, hasTarget: true, duplicate: true},
			} {
				t.Run(tc.name, func(t *testing.T) {
					dir := t.TempDir()
					write := func(name, body string) {
						t.Helper()
						if err := os.WriteFile(filepath.Join(dir, name), []byte(body), 0600); err != nil {
							t.Fatal(err)
						}
					}
					signature := "false"
					if tc.validSignature {
						signature = "true"
					}
					signed := fmt.Sprintf("%x  %s\n", sha256.Sum256([]byte("target")), archive)
					if tc.duplicate {
						signed += signed
					}
					write("other.zip", "other")
					write("checksums.txt", signed+fmt.Sprintf("%x  other.zip\n", sha256.Sum256([]byte("other"))))
					if tc.hasTarget {
						write(archive, "target")
					}
					cmd := exec.Command(shell, "-c", "cosign() { "+signature+"; }\n"+block)
					cmd.Dir = dir
					output, err := cmd.CombinedOutput()
					if (err == nil) != (tc.validSignature && tc.hasTarget && !tc.duplicate) {
						t.Fatalf("unexpected verification result: %v, %s", err, output)
					}
				})
			}
		})
	}
}
