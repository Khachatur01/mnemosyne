// View 5: Capture Jobs — Prominent Bulk File Capture + Background Capture Jobs queue.

import {
  MAX_FILE_BYTES,
  api,
  apiUpload,
  badge,
  busy,
  checkbox,
  details,
  el,
  emptyState,
  errorNotice,
  formatFileSize,
  formatTimestamp,
  notice,
  offsetFrom,
  pager,
  setChildren,
  spinnerNotice,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";

const ACCEPTED_FILE_TYPES = ".txt,.md,.markdown,.json,.pdf,.docx,.log,.csv,.html,audio/*";

export async function jobsView(route) {
  const offset = offsetFrom(route);

  // -------------------------------------------------------------------------
  // Bulk File Capture Card

  const queuedFiles = [];
  const fileInput = el("input", {
    type: "file",
    multiple: true,
    accept: ACCEPTED_FILE_TYPES,
    hidden: true,
  });
  const chipsHost = el("div", { class: "capture-chips", hidden: true });
  const uploadMsg = el("div");
  const sensitiveBox = checkbox("Sensitive (route only to allow_sensitive providers)", false);

  const renderQueuedChips = () => {
    chipsHost.hidden = queuedFiles.length === 0;
    setChildren(
      chipsHost,
      queuedFiles.map((file, idx) =>
        el(
          "span",
          { class: "chip" },
          svgIcon("paperclip", 12),
          `${file.name} (${formatFileSize(file.size)})`,
          el(
            "button",
            {
              type: "button",
              "aria-label": `Remove ${file.name}`,
              onclick: () => {
                queuedFiles.splice(idx, 1);
                renderQueuedChips();
              },
            },
            "×",
          ),
        ),
      ),
    );
  };

  const addFiles = (incoming) => {
    const warnings = [];
    for (const file of incoming) {
      if (file.size > MAX_FILE_BYTES) {
        warnings.push(`${file.name} (${formatFileSize(file.size)}) exceeds the 25 MiB limit.`);
        continue;
      }
      const key = `${file.name}:${file.size}:${file.lastModified}`;
      const exists = queuedFiles.some((f) => `${f.name}:${f.size}:${f.lastModified}` === key);
      if (!exists) {
        queuedFiles.push(file);
      }
    }
    renderQueuedChips();
    setChildren(uploadMsg, warnings.length ? notice("warning", warnings.join(" ")) : null);
  };

  fileInput.addEventListener("change", () => {
    if (fileInput.files.length) {
      addFiles([...fileInput.files]);
      fileInput.value = "";
    }
  });

  const dropzone = el(
    "div",
    {
      class: "dropzone",
      role: "button",
      tabindex: 0,
      "aria-label": "Drop files here or click to choose files for bulk capture",
      onclick: () => fileInput.click(),
      onkeydown: (evt) => {
        if (evt.key === "Enter" || evt.key === " ") {
          evt.preventDefault();
          fileInput.click();
        }
      },
      ondragover: (evt) => {
        evt.preventDefault();
        dropzone.classList.add("dragover");
      },
      ondragleave: () => dropzone.classList.remove("dragover"),
      ondrop: (evt) => {
        evt.preventDefault();
        dropzone.classList.remove("dragover");
        if (evt.dataTransfer && evt.dataTransfer.files.length) {
          addFiles([...evt.dataTransfer.files]);
        }
      },
    },
    svgIcon("upload", 22),
    el("strong", null, "Drop files here or click to browse"),
    el("span", { class: "hint" }, "Supports .txt, .md, .json, .pdf, .docx, and audio up to 25 MiB"),
  );

  const submitBtn = el("button", { type: "submit", class: "primary small" }, svgIcon("upload", 14), "Queue File Capture");
  const chooseBtn = el(
    "button",
    { type: "button", class: "small", onclick: () => fileInput.click() },
    svgIcon("paperclip", 14),
    "Choose files",
  );

  // -------------------------------------------------------------------------
  // Background Capture Jobs List

  const jobsHost = el("div", { class: "stack-sm" }, spinnerNotice("Loading capture jobs…"));
  let refreshTimer = null;

  const loadJobs = async () => {
    clearTimeout(refreshTimer);
    try {
      const res = await api("GET", `/v1/capture/jobs?limit=20&offset=${offset}`);
      const jobs = res.jobs || [];
      if (!jobs.length) {
        setChildren(
          jobsHost,
          emptyState("No background capture jobs", "Drop or choose .txt, .md, .json, .pdf, .docx, or audio files above."),
        );
        return;
      }
      setChildren(
        jobsHost,
        jobs.map((job) => {
          const tone = { queued: "", running: "accent", done: "success", failed: "danger", cancelled: "warning" }[job.state];
          const cancelBtn =
            job.state === "queued" || (job.state === "running" && !job.cancel_requested)
              ? el(
                  "button",
                  {
                    type: "button",
                    class: "small danger",
                    onclick: (evt) =>
                      busy(evt.currentTarget, null, async () => {
                        await api("DELETE", `/v1/capture/jobs/${encodeURIComponent(job.job_id)}`);
                        toast("success", "Capture job cancellation requested.");
                        await loadJobs();
                      }),
                  },
                  "Cancel",
                )
              : null;
          const retryBtn = job.retryable
            ? el(
                "button",
                {
                  type: "button",
                  class: "small primary",
                  onclick: (evt) =>
                    busy(evt.currentTarget, null, async () => {
                      await api("POST", `/v1/capture/jobs/${encodeURIComponent(job.job_id)}/retry`);
                      toast("success", "Capture job queued for retry.");
                      await loadJobs();
                    }),
                },
                "Retry",
              )
            : null;
          const retryHint =
            (job.state === "failed" || job.state === "cancelled") && !job.retryable
              ? el("span", { class: "hint" }, "Re-upload to retry")
              : null;
          const csCount = job.report?.changeset_ids?.length || 0;
          const changesetLink = csCount
            ? el(
                "a",
                { href: "#/today", class: "badge accent" },
                `Created ${csCount} ${csCount === 1 ? "ChangeSet" : "ChangeSets"} → Review in Today`,
              )
            : null;
          const rejected = job.report?.rejected || [];
          const rejectedBadge = rejected.length
            ? badge(`${rejected.length} rejected`, "warning")
            : null;
          const rejectedDetails = rejected.length
            ? details(
                `Rejected parts (${rejected.length})`,
                false,
                el(
                  "ul",
                  { class: "op-list" },
                  ...rejected.map((item) => {
                    const title = item.title ? ` (${item.title})` : "";
                    return el("li", { class: "op-item" }, `Part ${item.part}${title}: ${item.reason}`);
                  }),
                ),
              )
            : null;
          return el(
            "article",
            { class: "card stack-sm" },
            el(
              "div",
              { class: "row-inline between" },
              el("strong", null, job.source_reference),
              el("div", { class: "row-inline" }, badge(job.state, tone), rejectedBadge, cancelBtn, retryBtn, retryHint),
            ),
            el(
              "div",
              { class: "meta" },
              el("span", null, `${job.source_kind}`),
              el("span", null, `${job.parts_done}/${job.parts_total} parts`),
              el("span", null, formatTimestamp(job.created_at)),
            ),
            changesetLink ? el("div", { class: "row-inline" }, changesetLink) : null,
            rejectedDetails,
            job.error ? errorNotice(new Error(job.error)) : null,
          );
        }),
        pager(res.page, jobs.length),
      );
      if (offset === 0 && jobs.some((j) => j.state === "queued" || j.state === "running") && jobsHost.isConnected) {
        refreshTimer = setTimeout(loadJobs, 2500);
      }
    } catch (err) {
      setChildren(jobsHost, errorNotice(err));
    }
  };

  const uploadForm = el(
    "form",
    {
      class: "card stack",
      onsubmit: (evt) => {
        evt.preventDefault();
        busy(submitBtn, uploadMsg, async () => {
          if (!queuedFiles.length) {
            throw new Error("Choose or drop one or more files first.");
          }
          const filesToUpload = [...queuedFiles];
          for (let idx = 0; idx < filesToUpload.length; idx++) {
            const file = filesToUpload[idx];
            setChildren(uploadMsg, spinnerNotice(`Uploading ${file.name} (${idx + 1}/${filesToUpload.length})…`));
            const query = new URLSearchParams({
              file_name: file.name,
              source_kind: "web",
              source_reference: file.name,
            });
            if (sensitiveBox.input.checked) {
              query.set("sensitive", "true");
            }
            await apiUpload(`/v1/capture/file?${query}`, file);
          }
          queuedFiles.length = 0;
          renderQueuedChips();
          setChildren(uploadMsg);
          toast("success", `Queued ${filesToUpload.length} file(s) for background capture.`);
          await loadJobs();
        });
      },
    },
    el("h3", null, "Bulk File Capture"),
    el("p", { class: "hint m-0" }, "Queue documents, chat exports, or audio files for multi-part background extraction into ChangeSets."),
    fileInput,
    dropzone,
    chipsHost,
    sensitiveBox.label,
    el("div", { class: "actions" }, chooseBtn, submitBtn),
    uploadMsg,
  );

  await loadJobs();

  const refreshBtn = el(
    "button",
    {
      type: "button",
      class: "small",
      onclick: (evt) => busy(evt.currentTarget, null, loadJobs),
    },
    "Refresh",
  );

  return el(
    "div",
    { class: "stack" },
    viewHeader("Capture Jobs", "Upload files for background extraction and monitor or retry capture jobs."),
    uploadForm,
    el("div", { class: "section-head" }, el("h3", null, "Background Capture Jobs"), refreshBtn),
    jobsHost,
  );
}
