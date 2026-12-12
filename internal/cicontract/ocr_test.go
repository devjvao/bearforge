package cicontract

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"go.yaml.in/yaml/v3"
)

func TestOCRRequiredJobsMatchCIWorkflow(t *testing.T) {
	root := filepath.Join("..", "..")
	workflow, err := os.ReadFile(filepath.Join(root, ".github", "workflows", "ci.yml"))
	if err != nil {
		t.Fatal(err)
	}
	var ci struct {
		Jobs map[string]struct {
			Name     string
			Strategy struct {
				Matrix map[string][]string
			}
		}
	}
	if err := yaml.Unmarshal(workflow, &ci); err != nil {
		t.Fatal(err)
	}

	// The final expression branch names the actual PR check. The
	// metadata-only branch uses a different label for skipped jobs.
	literalName := regexp.MustCompile(`\|\| '([^']+)'\s*\}\}$`)
	matrixName := regexp.MustCompile(`\|\| format\('([^']*\{0\}[^']*)', matrix\.os\)\s*\}\}$`)
	var expected []string
	for id, job := range ci.Jobs {
		name := strings.TrimSpace(job.Name)
		matrix := job.Strategy.Matrix
		switch {
		case len(matrix) > 0:
			match := matrixName.FindStringSubmatch(name)
			if len(match) == 0 || len(matrix) != 1 || len(matrix["os"]) == 0 {
				t.Fatalf("unsupported CI job name or matrix for %q: %q, %v", id, name, matrix)
			}
			for _, runner := range matrix["os"] {
				expected = append(expected, strings.ReplaceAll(match[1], "{0}", runner))
			}
		case strings.HasPrefix(name, "${{"):
			match := literalName.FindStringSubmatch(name)
			if len(match) == 0 {
				t.Fatalf("unsupported CI job name for %q: %q", id, name)
			}
			expected = append(expected, match[1])
		case name == "":
			expected = append(expected, id)
		default:
			expected = append(expected, name)
		}
	}

	verifier, err := os.ReadFile(filepath.Join(root, ".github", "scripts", "ocr-ci.cjs"))
	if err != nil {
		t.Fatal(err)
	}
	_, jobList, found := strings.Cut(string(verifier), "const requiredJobs = ")
	if !found {
		t.Fatal("OCR verifier lacks the required CI job contract")
	}
	jobList, _, found = strings.Cut(jobList, ";")
	if !found {
		t.Fatal("OCR verifier lacks a complete job list")
	}
	var actual []string
	if err := json.Unmarshal([]byte(jobList), &actual); err != nil {
		t.Fatal(err)
	}
	slices.Sort(expected)
	slices.Sort(actual)
	if !slices.Equal(expected, actual) {
		t.Fatalf("CI job names changed; OCR requires %v, CI defines %v", actual, expected)
	}
}
