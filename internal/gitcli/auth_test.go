package gitcli

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/devjvao/bearforge/internal/domain"
)

func TestConnectionHelperFailureStopsLaterAccount(t *testing.T) {
	for _, failing := range []bool{false, true} {
		t.Run(fmt.Sprint(failing), func(t *testing.T) {
			root := t.TempDir()
			executable := filepath.Join(root, "Bear's Forge", "helper")
			if failing {
				if err := os.MkdirAll(filepath.Dir(executable), 0700); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(executable, []byte("#!/bin/sh\nexit 42\n"), 0700); err != nil {
					t.Fatal(err)
				}
			}
			remote := "https://git.example.com/team/api.git"
			key, helper, err := connectionHelper(ConnectionBinding{Connection: "work's account", GrantID: "grant", URL: remote, Executable: executable})
			if err != nil {
				t.Fatal(err)
			}
			cmd := exec.CommandContext(t.Context(), "git", "-c", key+".helper=", "-c", key+".helper="+helper, "-c", key+".helper=!f() { printf 'username=wrong-account\\npassword=wrong-secret\\n'; }; f", "credential", "fill")
			cmd.Env = append(os.Environ(), "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull, "GIT_TERMINAL_PROMPT=0")
			cmd.Stdin = strings.NewReader("url=" + remote + "\n\n")
			var output, diagnostics bytes.Buffer
			cmd.Stdout, cmd.Stderr = &output, &diagnostics
			err = cmd.Run()
			if err == nil || strings.Contains(output.String(), "wrong-account") {
				t.Fatalf("helper failure selected another account: %s, %v", output.String(), err)
			}
			if !strings.Contains(diagnostics.String(), "reinstall") {
				t.Fatalf("missing repair diagnostic: %s", diagnostics.String())
			}
		})
	}
}

func TestConnectionHelperPreservesQuotedMetadataAndSecretProtocol(t *testing.T) {
	root := t.TempDir()
	executable := filepath.Join(root, "Bear's Forge", "helper")
	if err := os.MkdirAll(filepath.Dir(executable), 0700); err != nil {
		t.Fatal(err)
	}
	// The helper accepts only routing metadata and the Git verb. The fake secret
	// is produced inside the helper, never placed in the generated command argv.
	script := "#!/bin/sh\n[ \"$1\" = auth ] && [ \"$2\" = git-credential ] && [ \"$4\" = \"work's account\" ] && [ \"$6\" = grant ] && [ \"${11}\" = get ] && [ \"$#\" = 11 ] || exit 42\nprintf 'username=selected\\npassword=helper-only-secret\\n\\n'\n"
	if err := os.WriteFile(executable, []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	remote := "https://git.example.com/team/api.git"
	key, helper, err := connectionHelper(ConnectionBinding{Connection: "work's account", GrantID: "grant", URL: remote, Executable: executable, RegistryPath: filepath.Join(root, "user's config", "auth.json")})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(helper, "helper-only-secret") {
		t.Fatal("secret included in helper command")
	}
	cmd := exec.CommandContext(t.Context(), "git", "-c", key+".helper=", "-c", key+".helper="+helper, "credential", "fill")
	cmd.Env = append(os.Environ(), "GIT_CONFIG_NOSYSTEM=1", "GIT_CONFIG_GLOBAL="+os.DevNull, "GIT_TERMINAL_PROMPT=0")
	cmd.Stdin = strings.NewReader("url=" + remote + "\n\n")
	out, err := cmd.CombinedOutput()
	if err != nil || !strings.Contains(string(out), "username=selected\npassword=helper-only-secret") {
		t.Fatalf("quoted helper invocation failed: %s, %v", out, err)
	}
}

func TestManagedConnectionKeepsOrdinaryGitCredentials(t *testing.T) {
	client, bare, root := fixture(t)
	ctx := t.Context()
	url := "https://git.example.com/scm/team/api.git"
	key := "credential." + url
	binding := ConnectionBinding{Connection: "work", GrantID: "grant", URL: url, Executable: filepath.Join(root, "managed-helper")}
	if err := os.WriteFile(binding.Executable, []byte("#!/bin/sh\nprintf 'username=managed\\npassword=fixture\\n\\n'\n"), 0700); err != nil {
		t.Fatal(err)
	}
	tree := filepath.Join(root, "checkout")
	if _, err := client.Run(ctx, bare, "worktree", "add", "--detach", tree, "main"); err != nil {
		t.Fatal(err)
	}
	native := "!f() { printf 'username=native\\npassword=fixture\\n\\n'; }; f"
	if _, err := client.Run(ctx, bare, "config", "--local", key+".helper", native); err != nil {
		t.Fatal(err)
	}
	other := "https://git.example.com/scm/team/other.git"
	if _, err := client.Run(ctx, bare, "config", "--local", "credential."+other+".helper", native); err != nil {
		t.Fatal(err)
	}
	if err := client.RemoveLegacyGitHelper(ctx, bare, ConnectionBinding{}, binding); err != nil {
		t.Fatal(err)
	}
	scoped, err := client.WithConnection(binding)
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		git      *Client
		url      string
		username string
	}{
		{client, url, "native"}, {scoped, url, "managed"},
		{scoped, other, "native"}, {client, url, "native"},
	} {
		out, err := tc.git.runWithInput(ctx, tree, nil, strings.NewReader("url="+tc.url+"\n\n"), "credential", "fill")
		if err != nil || !strings.Contains(string(out), "username="+tc.username+"\n") {
			t.Fatalf("Git did not select the %s credential: %v", tc.username, err)
		}
	}
	if _, err := client.Run(ctx, bare, "config", "--local", "--get", key+".useHttpPath"); !isExit(err, 1) {
		t.Fatal("ordinary Git inherited a managed credential setting")
	}
}

func TestReviewedConnectionCleansOnlyOwnedLegacySettings(t *testing.T) {
	client, bare, root := fixture(t)
	ctx := t.Context()
	for _, tc := range []struct {
		name       string
		pathValues []string
		wantPaths  []string
	}{
		{"legacy", []string{"true"}, nil},
		{"interrupted", nil, nil},
		{"edited", []string{"false"}, []string{"false"}},
		{"multiple", []string{"false", "true"}, []string{"false", "true"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			url := "https://git.example.com/scm/team/" + tc.name + ".git"
			old := ConnectionBinding{Connection: "work", GrantID: "first", URL: url, Executable: filepath.Join(root, "Smith's [old]", "bearforge.exe")}
			key := "credential." + url
			// Released helper from v0.3.0 through v1.0.0. Keep this independent
			// of the current managed helper so changes cannot invalidate migration.
			oldPath := strings.ReplaceAll(filepath.ToSlash(old.Executable), "'", "'\\''")
			legacy := `!f() { if result=$('` + oldPath + `' auth git-credential --connection 'work' --grant-id 'first' --url '` + url + `' "$@"); then printf '%s\n\n' "$result"; else printf 'quit=true\n\n'; printf '%s\n' 'Bearforge credential helper failed; reinstall Bearforge at its configured path or review the repository connection.' >&2; fi; }; f`
			add := func(suffix, value string) {
				t.Helper()
				if _, err := client.Run(ctx, bare, "config", "--local", "--add", key+suffix, value); err != nil {
					t.Fatal(err)
				}
			}
			add(".helper", "")
			add(".helper", legacy)
			add(".username", "native-user")
			for _, value := range tc.pathValues {
				add(".useHttpPath", value)
			}
			previous := old
			previous.Executable = filepath.Join(root, "new", "bearforge.exe")
			current := previous
			current.GrantID = "replacement"
			for range 2 {
				if err := client.RemoveLegacyGitHelper(ctx, bare, previous, current); err != nil {
					t.Fatal(err)
				}
			}
			if _, err := client.Run(ctx, bare, "config", "--local", "--get-all", key+".helper"); !isExit(err, 1) {
				t.Fatal("legacy helper or its reset remains")
			}
			paths, err := client.Run(ctx, bare, "config", "--local", "--get-all", key+".useHttpPath")
			if len(tc.wantPaths) == 0 {
				if !isExit(err, 1) {
					t.Fatal("legacy useHttpPath remains")
				}
			} else if err != nil || strings.TrimSuffix(string(paths), "\n") != strings.Join(tc.wantPaths, "\n") {
				t.Fatal("modified useHttpPath was changed")
			}
			if got, err := client.Config(ctx, bare, key+".username"); err != nil || got != "native-user" {
				t.Fatal("unrelated credential setting changed")
			}
		})
	}
}

func TestUnreviewedOrMixedLegacyHelperIsPreserved(t *testing.T) {
	client, bare, root := fixture(t)
	ctx := t.Context()
	for _, mixed := range []bool{false, true} {
		t.Run(fmt.Sprint(mixed), func(t *testing.T) {
			old := ConnectionBinding{Connection: "work", GrantID: "old", URL: fmt.Sprintf("https://git.example.com/%t.git", mixed), Executable: filepath.Join(root, "bearforge.exe")}
			key, helper, err := connectionHelper(old)
			if err != nil {
				t.Fatal(err)
			}
			values := []string{"", helper}
			reviewed := old
			if mixed {
				values = append(values, "native-helper")
			} else {
				reviewed.GrantID = "other"
			}
			for _, value := range values {
				if _, err := client.Run(ctx, bare, "config", "--local", "--add", key+".helper", value); err != nil {
					t.Fatal(err)
				}
			}
			if err := client.RemoveLegacyGitHelper(ctx, bare, ConnectionBinding{}, reviewed); err == nil {
				t.Fatal("unreviewed helper accepted")
			}
			got, err := client.Run(ctx, bare, "config", "--local", "--null", "--get-all", key+".helper")
			if err != nil || string(got) != strings.Join(values, "\x00")+"\x00" {
				t.Fatal("mixed or unreviewed helper chain changed")
			}
		})
	}
}

func TestLegacyHelperMigrationReportsInterruptedInstall(t *testing.T) {
	client, bare, _ := fixture(t)
	ctx := t.Context()
	for _, tc := range []struct {
		name       string
		pathValues []string
		confirmed  []string
	}{
		{"inherit helpers after first write", nil, nil},
		{"keep reset after path setting", []string{"true"}, []string{"", ""}},
		{"configure scoped helper", []string{"true"}, []string{"", "native-helper"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			current := ConnectionBinding{Connection: "team", GrantID: "grant", URL: "https://code.example.invalid/" + strings.ReplaceAll(tc.name, " ", "-") + ".git"}
			key := "credential." + current.URL
			add := func(suffix, value string) {
				t.Helper()
				if _, err := client.Run(ctx, bare, "config", "--local", "--add", key+suffix, value); err != nil {
					t.Fatal(err)
				}
			}
			check := func(suffix string, want []string) {
				t.Helper()
				got, err := client.localConfigValues(ctx, bare, key+suffix)
				if err != nil || !slices.Equal(got, want) {
					t.Fatalf("%s: got %q, want %q, err %v", suffix, got, want, err)
				}
			}
			add(".helper", "")
			for _, value := range tc.pathValues {
				add(".useHttpPath", value)
			}
			err := client.RemoveLegacyGitHelper(ctx, bare, ConnectionBinding{}, current)
			var conflict *domain.Error
			if !errors.As(err, &conflict) || conflict.Code != "conflict" || !strings.Contains(err.Error(), "empty") {
				t.Fatalf("expected an actionable conflict for an ambiguous credential reset, got %v", err)
			}
			check(".helper", []string{""})
			check(".useHttpPath", tc.pathValues)

			if len(tc.confirmed) == 0 {
				if _, err := client.Run(ctx, bare, "config", "--local", "--fixed-value", "--unset-all", key+".helper", ""); err != nil {
					t.Fatal(err)
				}
			} else {
				add(".helper", tc.confirmed[1])
			}
			if err := client.RemoveLegacyGitHelper(ctx, bare, ConnectionBinding{}, current); err != nil {
				t.Fatalf("retry after confirming native credential configuration: %v", err)
			}
			check(".helper", tc.confirmed)
			check(".useHttpPath", tc.pathValues)
		})
	}
}
