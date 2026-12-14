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
	const list = "${{ steps.verified.outputs.paths }}"
	for _, tc := range []struct {
		file, product, pattern string
	}{
		{file: "release.yml", product: "cli", pattern: "v*"},
		{file: "desktop-release.yml", product: "desktop", pattern: "desktop-v*"},
	} {
		t.Run(tc.product, func(t *testing.T) {
			var workflow struct {
				On struct {
					Push struct{ Tags []string }
				}
				Env  map[string]string
				Jobs map[string]struct {
					Uses  string
					With  map[string]string
					Steps []step
				}
			}
			raw, err := os.ReadFile(filepath.Join("..", "..", ".github", "workflows", tc.file))
			if err != nil {
				t.Fatal(err)
			}
			if err := yaml.Unmarshal(raw, &workflow); err != nil {
				t.Fatal(err)
			}
			tags := workflow.On.Push.Tags
			if len(tags) != 1 || tags[0] != tc.pattern || workflow.Env["RELEASE_KIND"] != tc.product {
				t.Fatalf("unexpected release trigger or kind: %v %q", tags, workflow.Env["RELEASE_KIND"])
			}
			checks := workflow.Jobs["verify"]
			if checks.Uses != "./.github/workflows/ci.yml" || checks.With["product"] != tc.product {
				t.Fatal("the workflow must require its own product checks")
			}
			var buildsCLI, packagesDesktop bool
			for _, job := range workflow.Jobs {
				for _, s := range job.Steps {
					buildsCLI = buildsCLI || strings.Contains(s.Run, "go run ./cmd/release")
					packagesDesktop = packagesDesktop || strings.Contains(s.Run, "package-desktop.ps1")
				}
			}
			if buildsCLI != (tc.product == "cli") || packagesDesktop != (tc.product == "desktop") {
				t.Fatal("workflow can only build its own product")
			}
			var verify, retain, publish step
			for _, s := range workflow.Jobs["release"].Steps {
				switch {
				case s.ID == "verified":
					verify = s
				case strings.HasPrefix(s.Uses, "actions/upload-artifact@"):
					retain = s
				case s.Name == "Publish verified artifacts":
					publish = s
				}
			}
			if verify.Run != "bash .github/scripts/stage-release.sh" || publish.Run != "bash .github/scripts/publish-release.sh" || retain.With["path"] != list || publish.Env["RELEASE_PATHS"] != list {
				t.Fatal("retained and published releases must consume the verified file list")
			}
			if publish.Env["RELEASE_MAKE_LATEST"] != "${{ needs.preflight.outputs.make-latest }}" {
				t.Fatal("publication must use the preflight latest designation")
			}
			identity := "https://github.com/${{ github.repository }}/.github/workflows/" + tc.file + "@${{ github.ref }}"
			if verify.Env["SIGNING_IDENTITY"] != identity || publish.Env["SIGNING_IDENTITY"] != identity {
				t.Fatalf("release must use the Cosign identity for %s", tc.file)
			}
		})
	}
}

func TestReleasePreflight(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("release preflight runs in Bash on Linux")
	}
	script, err := filepath.Abs("../../.github/scripts/release-preflight.sh")
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	git := func(args ...string) string {
		t.Helper()
		cmd := exec.CommandContext(t.Context(), "git", args...)
		cmd.Dir = dir
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("git %v: %v\n%s", args, err, out)
		}
		return strings.TrimSpace(string(out))
	}
	git("init", "--object-format=sha1", "--quiet")
	git("-c", "user.name=Release Test", "-c", "user.email=release@example.org",
		"-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "test release commit")
	commit := git("rev-parse", "HEAD")
	git("update-ref", "refs/remotes/origin/main", commit)

	for _, tc := range []struct {
		kind, tag, version, latest string
	}{
		{kind: "cli", tag: "v1.1.0", latest: "true"},
		{kind: "desktop", tag: "desktop-v0.1.0", version: "0.1.0", latest: "false"},
		{kind: "cli", tag: "v65536.0.0", latest: "true"},
		{kind: "cli", tag: "v1.1.0-rc.1+test", latest: "false"},
		{kind: "desktop", tag: "desktop-v65535.65535.65535", version: "65535.65535.65535", latest: "false"},
		{kind: "desktop", tag: "v1.1.0"},
		{kind: "cli", tag: "desktop-v0.1.0"},
		{kind: "cli", tag: "v01.1.0"},
		{kind: "cli", tag: "v1.1"},
		{kind: "cli", tag: "v1.1.0-rc.01"},
		{kind: "desktop", tag: "desktop-v0.1"},
		{kind: "desktop", tag: "desktop-v0.01.0"},
		{kind: "desktop", tag: "desktop-v0.1.0-rc.1"},
		{kind: "desktop", tag: "desktop-v0.1.0+test"},
		{kind: "desktop", tag: "desktop-v0.1.65536"},
	} {
		t.Run(tc.kind+"/"+tc.tag, func(t *testing.T) {
			ref := "refs/tags/" + tc.tag
			git("update-ref", ref, commit)
			output := filepath.Join(t.TempDir(), "output")
			cmd := exec.CommandContext(t.Context(), "bash", script)
			cmd.Dir = dir
			cmd.Env = append(os.Environ(), "RELEASE_KIND="+tc.kind, "GITHUB_REF="+ref, "GITHUB_REF_NAME="+tc.tag,
				"GITHUB_SHA="+commit, "GITHUB_OUTPUT="+output)
			result, err := cmd.CombinedOutput()
			if tc.latest == "" {
				if err == nil {
					t.Fatalf("preflight accepted an invalid tag: %s", result)
				}
				if _, err := os.Stat(output); !os.IsNotExist(err) {
					t.Fatalf("preflight emitted outputs for a rejected tag: %v", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("preflight: %v\n%s", err, result)
			}
			want := "commit=" + commit + "\ntag=" + tc.tag + "\ndesktop-version=" + tc.version + "\nmake-latest=" + tc.latest + "\n"
			if got, err := os.ReadFile(output); err != nil || string(got) != want {
				t.Fatalf("unexpected preflight outputs: %q (%v), want %q", got, err, want)
			}
		})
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
	const installer = "bearforge-desktop_0.1.0_windows_amd64_setup.exe"
	const sbom = "bearforge-desktop_0.1.0_windows_amd64.sbom.cdx.json"
	const certificate = "bearforge-desktop_0.1.0_windows_amd64.cer"
	const commit = "1234567890123456789012345678901234567890"
	scripts, err := filepath.Abs("../../.github/scripts")
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, stageFailure, publishFailure string
		desktop, prerelease                bool
	}{
		{name: "CLI release"},
		{name: "CLI prerelease", prerelease: true},
		{name: "desktop release", desktop: true},
		{name: "missing installer", desktop: true, stageFailure: "missing"},
		{name: "missing certificate", desktop: true, stageFailure: "missing certificate"},
		{name: "unexpected desktop asset", desktop: true, stageFailure: "extra"},
		{name: "extra certificate", desktop: true, stageFailure: "extra certificate"},
		{name: "changed installer", desktop: true, stageFailure: "altered"},
		{name: "changed certificate", desktop: true, stageFailure: "altered certificate"},
		{name: "attested digest under a different filename", desktop: true, stageFailure: "misnamed"},
		{name: "duplicate CLI checksum entry", stageFailure: "duplicate"},
		{name: "changed staged file", publishFailure: "changed"},
		{name: "incomplete draft", desktop: true, publishFailure: "incomplete"},
		{name: "existing draft", publishFailure: "existing"},
		{name: "tag moved after upload", desktop: true, publishFailure: "tag"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			dist := filepath.Join(dir, "dist")
			runner := filepath.Join(dir, "runner temp")
			desktop := filepath.Join(runner, "bearforge-desktop-download")
			verified := filepath.Join(runner, "bearforge-verified")
			if err := os.Mkdir(runner, 0700); err != nil {
				t.Fatal(err)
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
			version, kind, tag, latest := "", "cli", "v1.1.0", "true"
			if tc.prerelease {
				tag, latest = "v1.1.0-rc.1", "false"
			}
			names := []string{"archive.zip", "binary.sbom.cdx.json", "manifest.json"}
			if tc.desktop {
				version, kind, tag, latest = "0.1.0", "desktop", "desktop-v0.1.0", "false"
				names = []string{certificate, sbom, installer}
				if err := os.Mkdir(desktop, 0700); err != nil {
					t.Fatal(err)
				}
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
			} else {
				if err := os.Mkdir(dist, 0700); err != nil {
					t.Fatal(err)
				}
				var checksums strings.Builder
				for _, name := range names {
					content := "fixture " + name
					write(filepath.Join(dist, name), content)
					fmt.Fprintf(&checksums, "%x  %s\n", sha256.Sum256([]byte(content)), name)
				}
				if tc.stageFailure == "duplicate" {
					checksums.WriteString(checksums.String())
				}
				write(filepath.Join(dist, "checksums.txt"), checksums.String())
				write(filepath.Join(dist, "foreign.zip"), "outside signed set")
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
					"RELEASE_KIND="+kind, "RELEASE_MAKE_LATEST="+latest,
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
			inputPath := filepath.Join(dist, names[0])
			if tc.desktop {
				inputPath = filepath.Join(desktop, names[0])
			}
			original := read(inputPath)
			write(inputPath, "changed outside the verified copy")
			if read(paths[0]) != original {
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
      [[ "$*" == *"--signer-workflow owner/repo/.github/workflows/desktop-release.yml"* && "$*" == *"--source-ref $GITHUB_REF"* && "$*" == *"--source-digest $RELEASE_COMMIT"* ]] || return 1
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
         "$7" == --raw-field && "$8" == "tag_name=$RELEASE_TAG" &&
         "$9" == --raw-field && "${10}" == "make_latest=$RELEASE_MAKE_LATEST" ]] || return 1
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
	const desktopIdentity = "https://github.com/devjvao/bearforge/.github/workflows/desktop-release.yml@refs/tags/desktop-v0.1.0"
	generate.Env = append(os.Environ(), "RELEASE_KIND=desktop", "RELEASE_TAG=desktop-v0.1.0", "DESKTOP_VERSION=0.1.0", "SIGNING_IDENTITY="+desktopIdentity)
	notes, err := generate.Output()
	if err != nil {
		t.Fatalf("generate notes: %v", err)
	}
	if !strings.Contains(string(notes), "bearforge-desktop_0.1.0_windows_amd64_setup.exe") {
		t.Fatal("release notes omit the desktop installer filename")
	}
	if !strings.Contains(string(notes), "bearforge-desktop_0.1.0_windows_amd64.cer") || !strings.Contains(string(notes), "self-signed") {
		t.Fatal("release notes omit the self-signed desktop certificate")
	}
	if !strings.Contains(string(notes), desktopIdentity) || strings.Contains(string(notes), "Download a CLI archive") {
		t.Fatal("desktop notes must use the desktop identity and describe only desktop assets")
	}
	generate = exec.Command(shell, "../../.github/scripts/release-notes.sh")
	generate.Env = append(os.Environ(), "RELEASE_KIND=cli", "RELEASE_TAG=v0.2.0", "DESKTOP_VERSION=", "SIGNING_IDENTITY=expected-signer")
	cliOnlyNotes, err := generate.Output()
	if err != nil {
		t.Fatalf("generate CLI-only notes: %v", err)
	}
	if strings.Contains(string(cliOnlyNotes), "bearforge-desktop_") {
		t.Fatal("CLI-only release notes advertise desktop assets")
	}
	blocks := make(map[string]string)
	for source, snippet := range map[string]string{"guide": guide, "notes": fenced(string(cliOnlyNotes))} {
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
