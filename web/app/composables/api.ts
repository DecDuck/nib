import type { components } from '~/types/api'

// Generated from nib-server's OpenAPI spec (`pnpm gen:api`).
type Schemas = components['schemas']
export type User = Schemas['User']
export type Role = Schemas['Role']
export type Device = Schemas['Device']
export type ListUsersResponse = Schemas['ListUsersResponse']
export type ListDevicesResponse = Schemas['ListDevicesResponse']
export type CreateUserRequest = Schemas['CreateUserRequest']
export type DeviceApproval = Schemas['DeviceApproval']
export type InstallLink = Schemas['InstallLink']
export type PasswordChanged = Schemas['PasswordChanged']
export type AiModels = Schemas['AiModels']
export type SyncEntry = Schemas['SyncEntry']
export type FileList = Schemas['FileList']
export type FilesChanged = Schemas['FilesChanged']
export type FileView = Schemas['FileView']

/**
 * `$fetch` for nib-server, signed in by the session cookie. In the browser it
 * goes to /api on this origin (the dev proxy, or the ingress in production),
 * and the browser sends the cookie; during server-side rendering, straight to
 * nib-server, passing on the cookie the page was requested with.
 * Every request carries `X-Nib-Csrf`: nib-server refuses changes signed in by
 * the cookie without it.
 * Call it in setup and keep the result: it needs the Nuxt context.
 */
export function useApi() {
  const user = useState<User | null>('user')
  const forwarded = import.meta.server ? useRequestHeaders(['cookie']) : {}
  return $fetch.create({
    baseURL: import.meta.server ? useRuntimeConfig().apiUrl : '/api',
    onRequest({ options }) {
      options.headers.set('X-Nib-Csrf', '1')
      if (forwarded.cookie) {
        options.headers.set('Cookie', forwarded.cookie)
      }
    },
    onResponseError({ response }) {
      // The session was revoked or expired. The route middleware sends the
      // next navigation to the sign-in page.
      if (response.status === 401) {
        user.value = null
      }
    }
  })
}

/** The server's `{ message }`, or a fallback. */
export function errorMessage(err: unknown, fallback = 'Something went wrong.') {
  const data = (err as { data?: { message?: string } })?.data
  return data?.message ?? fallback
}
