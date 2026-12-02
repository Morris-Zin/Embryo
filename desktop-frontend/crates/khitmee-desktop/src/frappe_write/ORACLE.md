# ERPNext Desk form writes

Observed on 2026-12-02 with Playwright and Edge (`msedge`) against the
isolated bench at `http://127.0.0.1:18086`. The browser session was established
with `POST /api/method/login`. The bench redirects `/app/item/…` to
`/desk/item/…` and Desk resolves the Item to the Stock workspace.
`KM-BUNDLE-0097` was opened read-only to inspect the header. All writes used
disposable non-stock Items in the same Item Group and UOM.

## Header

At 1366 × 768 and 1920 × 1080, the header is a single row. The left group
contains the `Item` breadcrumb, the document title, and one indicator. A clean
Item shows `Enabled` in blue. Editing Description swaps it for the orange
`Not Saved` pill beside the title. The right group contains Duplicate, previous,
next, Menu, and Save, in that order. The indicator change leaves every action
in place. Previous and next are each 28 px wide, at viewport x=1177 and 1215
at 1366 px and x=1731 and 1769 at 1920 px. Save remains visible on a clean Item.

## Requests and feedback

The following requests were captured from `page.on('request')`. All paths
are relative to `/api/method/` and used POST with form-encoded arguments.

| Desk action | Method | Arguments | Visible result |
| --- | --- | --- | --- |
| Edit Description, then Save | `frappe.desk.form.save.savedocs` | `doc` is a JSON string with the complete edited document including child tables, name, doctype, modified, and `__unsaved`. `action=Save`. | `Saved` status alert, `Enabled` replaces `Not Saved`, and Activity records the Description change. REST readback confirmed the new Description. |
| Enter a tag in Add Tags | `frappe.desk.doctype.tag.tag.add_tag` | `tag`, `dt=Item`, `dn=<Item name>` | Entry closes and a removable tag chip appears under Tags. Desk also switches the indicator to `Not Saved` after the tag field changes. |
| Click Remove on the tag chip | `frappe.desk.doctype.tag.tag.remove_tag` | `tag`, `dt=Item`, `dn=<Item name>` | The chip disappears. `Not Saved` remains after the tag field changes. |
| Post a comment | `frappe.desk.form.utils.add_comment` | `reference_doctype=Item`, `reference_name`, `content=<div class="ql-editor read-mode"><p>…</p></div>`, `comment_email=<session User ID>`, `comment_by=<session user's full name>` | The comment appears in Activity with its author. |
| Assign to me, then Add | `frappe.desk.form.assign_to.add` | `doctype=Item`, `name`, `assign_to_me=1`, `assign_to` is a JSON array string, `description` is editor HTML seeded with the document title, `bulk_assign=false`, `re_assign=false`. Empty date and priority are omitted. | `Add to ToDo` closes and the new assignee appears under Assign, with Done and Cancel actions. |

Each listed write returned HTTP 200. Tags, comments, and assignments show success
in the corresponding part of the form. Submit and Cancel were not exercised.

The installed Desk client in `frappe/public/js/frappe/form/save.js` also shows
`No changes in document` on a clean Save without posting a write. Submit uses
`savedocs` with `action=Submit`. The Cancel button uses the dedicated
`frappe.desk.form.save.cancel` route with `doctype` and `name`. It can also
send `workflow_state_fieldname` and `workflow_state` when a workflow is active.
The server accepts a Cancel action in `savedocs` as well.

The installed `frappe/public/js/frappe/form/footer/form_timeline.js` gates the
comment menu's Delete action on Comment delete permission and ownership or
System Manager role. It asks `Delete comment?` before calling
`frappe.client.delete` with `doctype=Comment` and `name=<Comment ID>`.
The test comments and assignments were removed by REST during teardown.
