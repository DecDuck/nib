// Every page needs a signed-in user except those with `public: true` in their
// page meta; pages with `admin: true` also need an admin.
export default defineNuxtRouteMiddleware(async (to) => {
  if (to.meta.public) {
    return
  }
  const { user, token, fetchUser } = useAuth()
  if (!user.value && token.value) {
    await fetchUser()
  }
  if (!user.value) {
    return navigateTo({ path: '/login', query: to.fullPath === '/' ? {} : { next: to.fullPath } })
  }
  if (to.meta.admin && user.value.role !== 'admin') {
    return navigateTo('/')
  }
})
