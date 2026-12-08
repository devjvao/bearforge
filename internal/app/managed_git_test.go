package app_test

import (
	"context"
	"errors"
	"path/filepath"
	"testing"

	"github.com/devjvao/bearforge/internal/app"
	"github.com/devjvao/bearforge/internal/domain"
	"github.com/devjvao/bearforge/internal/gitcli"
)

// Local inspection works normally. A remote operation on the unbound client
// stands in for a private server refusing an unauthenticated request.
type localInspectionGit struct{ *gitcli.Client }

func (localInspectionGit) Fetch(context.Context, string) error {
	return errors.New("unbound fetch")
}

func (localInspectionGit) AdvertisedBranch(context.Context, string, string, string) (string, error) {
	return "", errors.New("unbound branch lookup")
}

func (localInspectionGit) FetchBranch(context.Context, string, string, string, string) error {
	return errors.New("unbound branch fetch")
}

func TestManagedGitReadsUseSavedHTTPSConnection(t *testing.T) {
	ctx := t.Context()
	s, store, remote := fixture(t)
	if _, err := s.AddRepository(ctx, "api", remote, false); err != nil {
		t.Fatal(err)
	}
	const origin = "https://code.example.invalid/scm/team/api.git"
	bare := filepath.Join(store.Root, "repos", "api.git")
	prGit(t, bare, "remote", "set-url", "origin", origin)
	prGit(t, bare, "config", "url."+filepath.ToSlash(remote)+".insteadOf", origin)
	prGit(t, remote, "branch", "topic")
	catalog, rev, err := store.LoadCatalog()
	if err != nil {
		t.Fatal(err)
	}
	repo := catalog.Repositories["api"]
	repo.Remotes["origin"] = origin
	// A registered repository bound after import has no discovery transport.
	repo.Provider = map[string]string{"connection": "team", "grant_id": "saved"}
	catalog.Repositories["api"] = repo
	if err := store.SaveCatalog(catalog, rev); err != nil {
		t.Fatal(err)
	}
	client := s.Git.(*gitcli.Client)
	s.Git = localInspectionGit{client}
	s.GitForConnection = func(req domain.CredentialRequest) (app.Git, error) {
		if req.Connection != "team" || req.GrantID != "saved" || req.GitURL != origin {
			return nil, errors.New("incorrect Git credential selection")
		}
		return client, nil
	}
	cleanups := 0
	s.RemoveLegacyGitHelper = func(_ context.Context, path string, _, req domain.CredentialRequest) error {
		if path != bare || req.GitURL != origin || req.GrantID != "saved" {
			return errors.New("incorrect legacy helper scope")
		}
		cleanups++
		return nil
	}
	if _, err := s.Sync(ctx, nil, 1, true); err != nil || cleanups != 0 {
		t.Fatalf("dry sync: %v, helper cleanups %d", err, cleanups)
	}
	if _, err := s.Sync(ctx, nil, 1, false); err != nil || cleanups != 1 {
		t.Fatalf("sync: %v, helper cleanups %d", err, cleanups)
	}
	if _, err := s.CreateWorkspace(ctx, "topic", "", false); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AddRepositories(ctx, app.AddRequest{Workspace: "topic", Repositories: []string{"api"}}); err != nil {
		t.Fatalf("workspace add: %v", err)
	}
	plan, err := s.PreviewWorkspaceUpdate(ctx, "topic", nil)
	if err != nil || len(plan.Rows) != 1 || plan.Rows[0].Status != "no_update" {
		t.Fatalf("workspace update review: %+v, %v", plan, err)
	}
	if _, err := applyWorktreeUpdate(t, ctx, s, app.UpdateWorktreeRequest{Workspace: "topic", Repository: "api", DryRun: true}); err != nil {
		t.Fatalf("individual update: %v", err)
	}
	if cleanups != 1 {
		t.Fatalf("workspace actions changed persisted helpers %d times", cleanups-1)
	}
	s.GitForConnection = nil
	if _, err := s.Sync(ctx, nil, 1, false); err == nil || app.ProblemFor(err).Code != "unavailable" {
		t.Fatalf("bound sync without a credential router: %v", err)
	}
	if _, err := s.CreateWorkspace(ctx, "offline", "", false); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AddRepositories(ctx, app.AddRequest{Workspace: "offline", Repositories: []string{"api"}, Offline: true}); err != nil {
		t.Fatalf("offline add needed credentials: %v", err)
	}
	prGit(t, filepath.Join(store.Root, "topic", "api"), "checkout", "--detach")
	if _, err := s.UpdateWorktree(ctx, app.UpdateWorktreeRequest{Workspace: "topic", Repository: "api", DryRun: true}); err == nil || app.ProblemFor(err).Code != "conflict" {
		t.Fatalf("detached checkout should be refused before routing credentials: %v", err)
	}
	// A different repository at the same installation has its own credentials.
	// Its workspace branch lookup must still work with the origin router absent.
	const fork = "https://code.example.invalid/scm/forks/api.git"
	s.Git = client
	prGit(t, bare, "remote", "add", "fork", fork)
	prGit(t, bare, "config", "--add", "url."+filepath.ToSlash(remote)+".insteadOf", fork)
	prGit(t, remote, "branch", "fork-topic")
	catalog, rev, err = store.LoadCatalog()
	if err != nil {
		t.Fatal(err)
	}
	catalog.Remote = "fork"
	catalog.Repositories["api"].Remotes["fork"] = fork
	if err := store.SaveCatalog(catalog, rev); err != nil {
		t.Fatal(err)
	}
	if _, err := s.CreateWorkspace(ctx, "fork-topic", "", false); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AddRepositories(ctx, app.AddRequest{Workspace: "fork-topic", Repositories: []string{"api"}, DryRun: true}); err != nil {
		t.Fatalf("a distinct remote used the origin's credential router: %v", err)
	}
}

func TestManagedGitSyncCredentialSelectionAndLegacyMigration(t *testing.T) {
	ctx := t.Context()
	s, store, remote := fixture(t)
	if _, err := s.AddRepository(ctx, "api", remote, false); err != nil {
		t.Fatal(err)
	}
	bare := filepath.Join(store.Root, "repos", "api.git")
	const https = "https://code.example.invalid/scm/team/api.git"
	const ssh = "ssh://git@code.example.invalid/team/api.git"
	t.Setenv("GIT_ALLOW_PROTOCOL", "file")
	for _, url := range []string{https, ssh} {
		prGit(t, bare, "config", "--add", "url."+filepath.ToSlash(remote)+".insteadOf", url)
	}
	for _, tc := range []struct {
		name, origin, connection, grant, tokenEnv string
		refuse                                    bool
		migrations                                int
	}{
		{"orphan grant", https, "", "orphan", "", true, 0},
		{"missing grant", https, "work", "", "", true, 0},
		{"API environment override", https, "", "orphan", "API_TOKEN", false, 0},
		{"native SSH", ssh, "", "orphan", "", false, 0},
		{"bound HTTPS with API override", https, "work", "saved", "API_TOKEN", false, 1},
		{"environment only", https, "", "", "API_TOKEN", false, 0},
		{"bound SSH with API override", ssh, "work", "saved", "API_TOKEN", false, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			prGit(t, bare, "remote", "set-url", "origin", tc.origin)
			catalog, rev, err := store.LoadCatalog()
			if err != nil {
				t.Fatal(err)
			}
			repo := catalog.Repositories["api"]
			repo.Remotes["origin"] = tc.origin
			repo.Provider = map[string]string{"connection": tc.connection, "grant_id": tc.grant, "token_env": tc.tokenEnv}
			catalog.Repositories["api"] = repo
			if err := store.SaveCatalog(catalog, rev); err != nil {
				t.Fatal(err)
			}
			migrations := 0
			s.RemoveLegacyGitHelper = func(_ context.Context, path string, previous, current domain.CredentialRequest) error {
				if path != bare || previous.Connection != "" || current.GitURL != https || current.Connection != "work" || current.GrantID != "saved" {
					return errors.New("legacy migration received the wrong binding")
				}
				migrations++
				return nil
			}
			_, err = s.Sync(ctx, []string{"api"}, 1, false)
			if migrations != tc.migrations {
				t.Errorf("migrated %d saved helpers, want %d", migrations, tc.migrations)
			}
			if tc.refuse {
				if err == nil || app.ProblemFor(err).Code != "invalid" {
					t.Fatalf("incomplete saved binding should be refused before transfer: %v", err)
				}
			} else if err != nil {
				t.Fatalf("expected native Git: %v", err)
			}
		})
	}
}
