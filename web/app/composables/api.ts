import type { components } from '~/types/api'

// Generated from nib-server's OpenAPI spec (`pnpm gen:api`).
type Schemas = components['schemas']
export type User = Schemas['User']
export type Role = Schemas['Role']
export type Device = Schemas['Device']
export type LoginResponse = Schemas['LoginResponse']
export type ListUsersResponse = Schemas['ListUsersResponse']
export type ListDevicesResponse = Schemas['ListDevicesResponse']
export type CreateUserRequest = Schemas['CreateUserRequest']
export type DeviceApproval = Schemas['DeviceApproval']
export type InstallLink = Schemas['InstallLink']

/** The signed-in user's token. A cookie, so server-side rendering has it too. */
export function useToken() {
  return useCookie<string | null>('nib_token', {
    maxAge: 60 * 60 * 24 * 30,
    sameSite: 'lax'
  })
}

/**
 * `$fetch` for nib-server, sending the token. In the browser it goes to /api
 * on this origin (the dev proxy, or the ingress in production); during
 * server-side rendering, straight to nib-server.
 * Call it in setup and keep the result: it needs the Nuxt context.
 */
export function useApi() {
  const token = useToken()
  const user = useState<User | null>('user')
  return $fetch.create({
    baseURL: import.meta.server ? useRuntimeConfig().apiUrl : '/api',
    onRequest({ options }) {
      if (token.value) {
        options.headers.set('Authorization', `Bearer ${token.value}`)
      }
    },
    onResponseError({ response }) {
      // The token was revoked or expired: forget it. The route middleware
      // sends the next navigation to the sign-in page.
      if (response.status === 401 && token.value) {
        token.value = null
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
