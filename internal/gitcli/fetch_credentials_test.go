package gitcli

import (
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestFetchUsesEachRemoteCredentialAndKeepsFetchHead(t *testing.T) {
	c, bare, root := fixture(t)
	ctx := t.Context()
	seed := filepath.Join(root, "remote")
	run := func(path string, args ...string) {
		t.Helper()
		if _, err := c.Run(ctx, path, args...); err != nil {
			t.Fatal(err)
		}
	}
	run(seed, "branch", "origin-topic")
	child := filepath.Join(root, "child.git")
	run("", "clone", "--bare", "--no-local", seed, child)
	run(child, "branch", "child-topic")
	run(seed, "update-server-info")
	run(child, "update-server-info")
	parentFiles := http.StripPrefix("/team/api/", http.FileServer(http.Dir(filepath.Join(seed, ".git"))))
	childFiles := http.StripPrefix("/team/api/child.git/", http.FileServer(http.Dir(child)))
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		files, user := parentFiles, "managed"
		if strings.HasPrefix(r.URL.Path, "/team/api/child.git/") {
			files, user = childFiles, "native"
		}
		login, _, ok := r.BasicAuth()
		if ok && login != user {
			t.Errorf("wrong credential at %s: got %q, want %q", r.URL.Path, login, user)
		}
		if !ok || login != user {
			w.Header().Set("WWW-Authenticate", `Basic realm="test"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		files.ServeHTTP(w, r)
	}))
	t.Cleanup(server.Close)
	origin := server.URL + "/team/api"
	run(bare, "remote", "set-url", "origin", origin)
	run(bare, "remote", "add", "child", origin+"/child.git")
	run(bare, "remote", "add", "archived", origin+"/unavailable.git")
	run(bare, "config", "remote.archived.skipFetchAll", "true")
	// Remote groups must not redirect a fetch away from its planned remote.
	run(bare, "config", "remotes.origin", "child")
	run(bare, "config", "http.sslVerify", "false")
	run(bare, "config", "http.proxy", "")
	run(bare, "config", "credential.helper", "!f() { printf 'username=native\\npassword=fixture\\n\\n'; }; f")
	executable := filepath.Join(root, "managed-helper")
	if err := os.WriteFile(executable, []byte("#!/bin/sh\nprintf 'username=managed\\npassword=fixture\\n\\n'\n"), 0700); err != nil {
		t.Fatal(err)
	}
	scoped, err := c.WithConnection(ConnectionBinding{Connection: "team", GrantID: "grant", URL: origin, Executable: executable})
	if err != nil {
		t.Fatal(err)
	}
	if err := scoped.Fetch(ctx, bare); err != nil {
		t.Fatal(err)
	}
	for _, ref := range []string{"refs/remotes/origin/origin-topic", "refs/remotes/child/child-topic"} {
		if _, err := c.Resolve(ctx, bare, ref); err != nil {
			t.Fatal(err)
		}
	}
	head, err := os.ReadFile(filepath.Join(bare, "FETCH_HEAD"))
	originRow := strings.Index(string(head), "'origin-topic' of "+origin+"\n")
	childRow := strings.Index(string(head), "'child-topic' of "+origin+"/child")
	if err != nil || originRow < 0 || childRow <= originRow {
		t.Fatalf("FETCH_HEAD should preserve both remotes in Git configuration order: %s, %v", head, err)
	}

	// The literal origin stays registered, but Git now fetches a different
	// repository. The rewritten endpoint requires the native credential.
	run(bare, "config", "remote.child.skipFetchAll", "true")
	run(bare, "config", "url."+origin+"/child.git.insteadOf", origin)
	if err := scoped.Fetch(ctx, bare); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Resolve(ctx, bare, "refs/remotes/origin/child-topic"); err != nil {
		t.Fatal(err)
	}
}
