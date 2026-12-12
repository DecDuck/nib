{{- define "nib.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "nib.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{/* Selector labels for one component: (dict "ctx" $ "component" "server") */}}
{{- define "nib.selectorLabels" -}}
app.kubernetes.io/name: {{ .ctx.Chart.Name }}
app.kubernetes.io/instance: {{ .ctx.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{/* An image reference: (dict "ctx" $ "image" .Values.server.image) */}}
{{- define "nib.image" -}}
{{- printf "%s:%s" .image.repository (.image.tag | default .ctx.Chart.AppVersion) -}}
{{- end -}}

{{- define "nib.publicUrl" -}}
{{- if .Values.publicUrl -}}
{{- .Values.publicUrl | trimSuffix "/" -}}
{{- else -}}
{{- printf "%s://%s" (ternary "https" "http" .Values.ingress.tls.enabled) .Values.ingress.host -}}
{{- end -}}
{{- end -}}

{{- define "nib.ingressTlsSecret" -}}
{{- .Values.ingress.tls.secretName | default (printf "%s-tls" (include "nib.fullname" .)) -}}
{{- end -}}

{{/* Your own Postgres: the Secret with DATABASE_URL. */}}
{{- define "nib.databaseSecret" -}}
{{- .Values.server.database.existingSecret | default (printf "%s-database" (include "nib.fullname" .)) -}}
{{- end -}}

{{/* The chart's Postgres. */}}
{{- define "nib.postgres" -}}
{{- printf "%s-postgres" (include "nib.fullname" .) -}}
{{- end -}}

{{- define "nib.postgresSecret" -}}
{{- .Values.postgres.existingSecret | default (include "nib.postgres" .) -}}
{{- end -}}

{{- define "nib.postgresSecretKey" -}}
{{- ternary .Values.postgres.existingSecretKey "password" (not (empty .Values.postgres.existingSecret)) -}}
{{- end -}}

{{/* Both app containers run unprivileged, with nothing to write to. */}}
{{- define "nib.securityContext" -}}
allowPrivilegeEscalation: false
readOnlyRootFilesystem: true
runAsNonRoot: true
capabilities:
  drop: [ALL]
seccompProfile:
  type: RuntimeDefault
{{- end -}}
